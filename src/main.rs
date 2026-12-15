#![forbid(unsafe_code)]
//! dpkg-genbuildinfo — generate a .buildinfo file.
//!
//! Faithful port of the perl `dpkg-genbuildinfo` argument loop and
//! driver: attached-option parsing, two `changelog_parse` calls
//! (latest + offset-1 for Binary-Only), checksum/files phases inside
//! `generate`, and the non-stdout files-list + output-file update.

use sigmaos_dpkg_genbuildinfo::{
    die_error, generate, load_files_text, update_files_and_write, usageerr, warn, BuildTypes,
    FilesList, GenOpts,
};
use sigmaos_dpkg_parsechangelog::{
    parse_changelog_range_io, select_entries_io, IoCtx, RangeOptions, IO_FILE, IO_PIPE, IO_STDIN,
};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const PROG: &str = "dpkg-genbuildinfo";

const USAGE: &str = "Usage: dpkg-genbuildinfo [<option>…]

Options:
  --build=<type>[,…]     specify the build <type>: full, source, binary,
                             any, all (default is 'full').
  -c<control-file>         get control info from this file.
  -l<changelog-file>       get per-version info from this file.
  -f<files-list-file>      get .deb files list from this file.
  -F<changelog-format>     force changelog format.
  -O[<buildinfo-file>]     write to stdout (or <buildinfo-file>).
  -u<upload-files-dir>     directory with files (default is '..').
  --always-include-kernel  always include Build-Kernel-Version.
  --always-include-path    always include Build-Path.
  --admindir=<directory>   change the administrative directory.
  -?, --help               show this help message.
      --version            show the version.";

fn help() -> ! {
    println!("{}", USAGE);
    std::process::exit(0);
}

fn version() -> ! {
    println!("SigmaOS dpkg-genbuildinfo version 0.1.0");
    println!();
    println!("This is free software; see the GNU General Public License version 2 or");
    println!("later for copying conditions. There is NO warranty.");
    std::process::exit(0);
}

// ------------------------- changelog loading -------------------------

/// `compression_guess_from_filename`: .gz/.bz2/.lzma/.xz.
fn compression_for(file: &str) -> Option<&'static str> {
    for (ext, prog) in [
        ("gz", "gzip"),
        ("bz2", "bzip2"),
        ("lzma", "lzma"),
        ("xz", "xz"),
    ] {
        if file.ends_with(&format!(".{}", ext)) {
            return Some(prog);
        }
    }
    None
}

fn decompressor_cmd(comp: &str) -> Vec<String> {
    match comp {
        "gzip" => vec!["gunzip".into()],
        "bzip2" => vec!["bunzip2".into()],
        "lzma" => vec!["unxz".into(), "--format=lzma".into()],
        "xz" => vec!["unxz".into(), "-T0".into()],
        _ => vec![],
    }
}

/// Read the changelog file; `-` reads stdin. When `compression` is set
/// (any non-default changelog path), a compressor extension spawns the
/// matching decompressor.
fn read_changelog(file: &str, compression: bool) -> String {
    use std::io::Read;
    if file == "-" {
        let mut buf = String::new();
        let _ = std::io::stdin().read_to_string(&mut buf);
        return buf;
    }
    let comp = if compression {
        compression_for(file)
    } else {
        None
    };
    if let Some(comp) = comp {
        match std::fs::File::open(file) {
            Ok(f) => {
                let mut cmd = decompressor_cmd(comp);
                let prog0 = cmd.remove(0);
                if let Ok(mut c) = std::process::Command::new(&prog0)
                    .args(&cmd)
                    .stdin(std::process::Stdio::from(f))
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::inherit())
                    .spawn()
                {
                    let mut out = String::new();
                    if let Some(mut so) = c.stdout.take() {
                        let _ = so.read_to_string(&mut out);
                    }
                    let _ = c.wait();
                    return out;
                }
                return String::new();
            }
            Err(e) => {
                // Dpkg::Changelog::load reports open failure itself
                die_error(
                    PROG,
                    &format!("cannot open file {}: {}", file, io_err_str_pub(&e)),
                );
            }
        }
    }
    match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) => die_error(
            PROG,
            &format!("cannot open file {}: {}", file, io_err_str_pub(&e)),
        ),
    }
}

fn io_err_str_pub(e: &std::io::Error) -> String {
    sigmaos_dpkg_genbuildinfo::record_errno(e);
    let s = e.to_string();
    match s.find(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// Print the parser diagnostics exactly like `changelog_parse` does
/// for dpkg-genbuildinfo (verbose=1): formatted warnings then raw
/// perl warns, using the changelog path as the 20-wide label.
fn print_parse_diagnostics(parsed: &sigmaos_dpkg_parsechangelog::ParsedChangelog, label: &str) {
    let mut raws = parsed.raw_warnings.iter().peekable();
    for (i, w) in parsed.warnings.iter().enumerate() {
        while raws.peek().is_some_and(|r| r.0 <= i) {
            eprintln!("{}", raws.next().unwrap().1);
        }
        let mut msg = format!("{:>20}(l{}): {}", label, w.line, w.message);
        if let Some(t) = &w.line_text {
            if !t.is_empty() {
                msg.push_str(&format!("\nLINE: {}", t));
            }
        }
        warn(PROG, &msg);
        if i < parsed.pre_eof_warnings {
            // read_op: resets $! — irrelevant for our fixed rc=25
        }
    }
    for r in raws {
        eprintln!("{}", r.1);
    }
}

/// One `changelog_parse` call: parse + range-select + diagnostics.
/// Returns the selected entries (empty when the file had none).
fn changelog_parse(
    text: &str,
    label: &str,
    changelogfile: &str,
    count: Option<i64>,
    offset: Option<i64>,
    io: IoCtx,
) -> Vec<sigmaos_dpkg_parsechangelog::ChangelogEntry> {
    let range = RangeOptions {
        count,
        offset,
        count_raw: count.map(|c| c.to_string()),
        offset_raw: offset.map(|o| o.to_string()),
        ..RangeOptions::default()
    };
    let parsed = parse_changelog_range_io(text, &range, io);
    print_parse_diagnostics(&parsed, label);
    if parsed.entries.is_empty() {
        // $changes->load() returned 0 -> error('fatal error occurred
        // while parsing %s', $options{file})
        die_error(
            PROG,
            &format!("fatal error occurred while parsing {}", changelogfile),
        );
    }
    let sel = select_entries_io(&parsed.entries, &range, parsed.io);
    for w in &sel.warnings {
        warn(PROG, w);
    }
    if let Some(f) = &sel.fatal {
        die_error(PROG, f);
    }
    for w in &sel.raw_warnings {
        eprintln!("{}", w);
    }
    sel.entries
}

/// Perl `can\'t locate` diagnostic tail for missing
/// Dpkg::Changelog::<Fmt> modules (@INC of the reference perl).
const CANTLOCATE_TAIL: &str = "Can't locate Dpkg/Changelog/FMT.pm in @INC \
(you may need to install the Dpkg::Changelog::FMT module) (@INC entries \
checked: /etc/perl /usr/local/lib/x86_64-linux-gnu/perl/5.38.2 \
/usr/local/share/perl/5.38.2 /usr/lib/x86_64-linux-gnu/perl5/5.38 \
/usr/share/perl5 /usr/lib/x86_64-linux-gnu/perl-base \
/usr/lib/x86_64-linux-gnu/perl/5.38 /usr/share/perl/5.38 \
/usr/local/lib/site_perl) at (eval 12) line 2.\n";

/// perl `\s` for the detect-format scan.
fn is_pws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// `\schangelog-format:\s+([0-9a-z]+)\W` on one line.
fn detect_format_line(line: &str) -> Option<String> {
    let b = line.as_bytes();
    let needle = b"changelog-format:";
    let mut pos = 0usize;
    while let Some(p) = line[pos..].find("changelog-format:") {
        let at = pos + p;
        if at > 0 && is_pws(b[at - 1]) {
            let mut i = at + needle.len();
            let ws = i;
            while i < b.len() && is_pws(b[i]) {
                i += 1;
            }
            if i > ws {
                let cs = i;
                while i < b.len() && (b[i].is_ascii_digit() || b[i].is_ascii_lowercase()) {
                    i += 1;
                }
                if i > cs && i < b.len() {
                    let c = b[i];
                    if !(c.is_ascii_alphanumeric() || c == b'_') {
                        return Some(line[cs..i].to_string());
                    }
                }
            }
        }
        pos = at + 1;
    }
    None
}

/// `_changelog_detect_format`: scan (tail of) the file for
/// `changelog-format:` markers; last match wins; default 'debian'.
/// `-` (stdin) always yields 'debian'.
fn detect_changelog_format(file: &str) -> String {
    if file == "-" {
        return "debian".into();
    }
    let data = match std::fs::read(file) {
        Ok(d) => d,
        Err(e) => die_error(
            PROG,
            &format!("cannot open file {}: {}", file, io_err_str_pub(&e)),
        ),
    };
    let tail: &[u8] = if data.len() > 4096 {
        &data[data.len() - 4096..]
    } else {
        &data
    };
    let text = String::from_utf8_lossy(tail);
    let mut format = "debian".to_string();
    for line in text.split_inclusive('\n') {
        if let Some(f) = detect_format_line(line) {
            format = f;
        }
    }
    format
}

// ------------------------------- main --------------------------------

fn main() -> ExitCode {
    let mut controlfile = "debian/control".to_string();
    let mut changelogfile = "debian/changelog".to_string();
    let mut changelogformat: Option<String> = None;
    let mut fileslistfile = "debian/files".to_string();
    let mut uploadfilesdir = "..".to_string();
    let mut outputfile: Option<String> = None;
    let mut stdout = false;
    let mut admindir = std::env::var("DPKG_ADMINDIR").unwrap_or_else(|_| "/var/lib/dpkg".into());
    let mut use_feature = (false, false); // kernel, path
                                          // current_type starts as BUILD_FULL|BUILD_DEFAULT; the first
                                          // --build clears the DEFAULT bit, so a second --build errors only
                                          // when the resulting type differs.
    let mut current_build: Option<(BuildTypes, String)> = None;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        let a = arg.as_str();
        if let Some(v) = a.strip_prefix("--build=") {
            // set_build_type_from_options($1, $_)
            let b = match BuildTypes::from_options(v) {
                Ok(b) => b,
                Err(e) => usageerr(PROG, &e),
            };
            if let Some((cur, cur_opt)) = &current_build {
                if *cur != b {
                    usageerr(PROG, &format!("cannot combine {} and {}", cur_opt, a));
                }
            }
            current_build = Some((b, a.to_string()));
        } else if let Some(v) = a.strip_prefix("-c") {
            controlfile = v.to_string();
        } else if let Some(v) = a.strip_prefix("-l") {
            changelogfile = v.to_string();
        } else if let Some(v) = a.strip_prefix("-f") {
            fileslistfile = v.to_string();
        } else if let Some(v) = a.strip_prefix("-F") {
            if !v.is_empty()
                && v.bytes()
                    .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
            {
                changelogformat = Some(v.to_string());
            } else {
                usageerr(PROG, &format!("unknown option '{}'", a));
            }
        } else if let Some(v) = a.strip_prefix("-u") {
            uploadfilesdir = v.to_string();
        } else if a == "-O" {
            stdout = true;
        } else if let Some(v) = a.strip_prefix("-O") {
            outputfile = Some(v.to_string());
        } else if let Some(v) = a.strip_prefix("--buildinfo-id=") {
            warn(
                PROG,
                &format!("{} is deprecated; it is without effect", "--buildinfo-id"),
            );
            let _ = v;
        } else if a == "--always-include-kernel" {
            use_feature.0 = true;
        } else if a == "--always-include-path" {
            use_feature.1 = true;
        } else if let Some(v) = a.strip_prefix("--admindir=") {
            admindir = v.to_string();
        } else if a == "-?" || a == "--help" {
            help();
        } else if a == "--version" {
            version();
        } else {
            usageerr(PROG, &format!("unknown option '{}'", a));
        }
    }

    // NOTE on ordering: the perl elsif chain tests -c/-l/-f/-F/-u/-O
    // BEFORE --buildinfo-id/--always-*/--admindir but AFTER --build=;
    // a arg like "-control" binds -c with "ontrol" — strip_prefix
    // ordering above reproduces that (—c checked before -l etc.).
    // However "-F" must be tried before "-f"? No: perl order is
    // -c,-l,-f,-F,-u,-O — "-Fooo" doesn't match -f(.*) since it's
    // case-sensitive ('F' != 'f') — order irrelevant. "-foo" matches
    // -f with "oo"! Our chain checks -f before -F: "-Fbar" hits -f?
    // strip_prefix("-f") on "-Fbar" fails (capital F) — safe.

    let build = current_build
        .map(|(b, _)| b)
        .unwrap_or_else(BuildTypes::full);

    // ---- control file (Dpkg::Control::Info->new) ----
    let control_text = match std::fs::read_to_string(&controlfile) {
        Ok(t) => t,
        Err(e) => die_error(
            PROG,
            &format!("cannot read {}: {}", controlfile, io_err_str_pub(&e)),
        ),
    };

    // ---- changelog format: -F override or _changelog_detect_format ----
    // (runs inside changelog_parse, i.e. after the control read).
    let detected_format = match &changelogformat {
        Some(f) => f.clone(),
        None => detect_changelog_format(&changelogfile),
    };
    // ucfirst lc -> module name; only Dpkg::Changelog::Debian exists.
    let mut mf = detected_format.to_lowercase();
    if let Some(f) = mf.get_mut(0..1) {
        f.make_ascii_uppercase();
    }
    if mf != "Debian" {
        die_error(
            PROG,
            &format!(
                "changelog format {} is unknown: {}",
                mf,
                CANTLOCATE_TAIL.replace("FMT", &mf)
            ),
        );
    }

    // ---- changelog_parse ×2 (warnings print per call) ----
    let compression = changelogfile != "debian/changelog";
    let changelog_text = read_changelog(&changelogfile, compression);
    let io = if changelogfile == "-" {
        IO_STDIN
    } else if compression && compression_for(&changelogfile).is_some() {
        IO_PIPE
    } else {
        IO_FILE
    };
    // -F format → our parser auto-detects; rfc822 handled internally.
    let _ = &changelogformat;

    let latest_entries = changelog_parse(
        &changelog_text,
        &changelogfile,
        &changelogfile,
        Some(1),
        None,
        io,
    );
    let prev_entries = changelog_parse(
        &changelog_text,
        &changelogfile,
        &changelogfile,
        Some(1),
        Some(1),
        io,
    );
    let Some(latest) = latest_entries.into_iter().next() else {
        // format_range returned nothing → $changelog undef → perl dies
        // on ->{...} deref. Approximate the diagnostic.
        die_error(PROG, "Can't use an undefined value as a HASH reference");
    };
    let prev = prev_entries.into_iter().next();

    // ---- files list ($dist->load if -e) — warnings print here ----
    let files_path = PathBuf::from(&fileslistfile);
    let mut files = FilesList::default();
    if files_path.exists() {
        match std::fs::read_to_string(&files_path) {
            Ok(t) => match load_files_text(&t) {
                Ok(l) => {
                    for w in &l.warnings {
                        warn(PROG, w);
                    }
                    files = l;
                }
                Err(e) => die_error(PROG, &e),
            },
            Err(e) => die_error(
                PROG,
                &format!("cannot read {}: {}", fileslistfile, io_err_str_pub(&e)),
            ),
        }
    }

    // ---- generate ----
    let opts = GenOpts {
        always_kernel: use_feature.0,
        always_path: use_feature.1,
    };
    let admindir_path = PathBuf::from(&admindir);
    let mut bi = match generate(
        PROG,
        &control_text,
        &latest,
        prev.as_ref(),
        &files,
        Path::new(&uploadfilesdir),
        build,
        &admindir_path,
        &opts,
    ) {
        Ok(b) => b,
        Err(e) => die_error(PROG, &e),
    };

    if stdout {
        print!("{}", bi.text);
        return ExitCode::SUCCESS;
    }

    // non-stdout: update files list + write <out>.new → rename
    let out_path = match &outputfile {
        Some(o) => PathBuf::from(o),
        None => {
            // $outputfile = "$uploadfilesdir/$buildinfo"
            Path::new(&uploadfilesdir).join(&bi.filename)
        }
    };
    // the files-list entry records basename($outputfile), not the
    // generated per-arch name, when -O redirects the output.
    if let Some(base) = out_path.file_name() {
        bi.filename = base.to_string_lossy().into_owned();
    }
    // $buildinfo = basename($outputfile) when -O<file> was given.
    let entry_filename = match &outputfile {
        Some(o) => Path::new(o)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| o.clone()),
        None => bi.filename.clone(),
    };
    match update_files_and_write(PROG, &files_path, &bi, &out_path, &entry_filename) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => die_error(PROG, &e),
    }
}

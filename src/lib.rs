#![forbid(unsafe_code)]
//! dpkg-genbuildinfo — generate Debian `.buildinfo` files.
//!
//! Faithful port of dpkg's perl `dpkg-genbuildinfo` (dpkg 1.22.x) and the
//! `Dpkg::Dist::Files`, `Dpkg::Checksums`, `Dpkg::Deps`,
//! `Dpkg::Control::FieldsCore` (CTRL_FILE_BUILDINFO order) and
//! `Dpkg::Vendor::Debian` pieces it drives: debian/files parsing with
//! duplicate detection, ordered checksum collection, the
//! installed-build-depends closure over `$admindir/status`, vendor
//! taint/path hooks, and the deb822 field renderer.

use md5::{Digest, Md5};
use sha1::Sha1;
use sha2::Sha256;
use sigmaos_dpkg_architecture as arch;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::OnceLock;

// ---------------------------------------------------------------------
// small helpers
// ---------------------------------------------------------------------

/// strerror(3)-style text without Rust's ` (os error N)` suffix.
/// perl `$!` — errno of the last failed syscall; the first
/// `report_pretty` color probe stores ENOTTY (25) like the reference.
static LAST_ERRNO: AtomicI32 = AtomicI32::new(0);
static USE_COLOR: OnceLock<bool> = OnceLock::new();

/// Record `$!` for a failed syscall.
pub fn record_errno(e: &io::Error) {
    LAST_ERRNO.store(e.raw_os_error().unwrap_or(0), Ordering::Relaxed);
}

/// `setup_color()` — cached `state $use_color`. `DPKG_COLORS=auto`
/// probes `-t *STDOUT or -t *STDERR`; each failed `-t` sets `$!` to
/// ENOTTY, which later leaks into `die` exit statuses.
fn setup_color() -> bool {
    *USE_COLOR.get_or_init(|| {
        let mode = std::env::var("DPKG_COLORS").unwrap_or_else(|_| "auto".to_string());
        if mode == "auto" {
            if std::io::stdout().is_terminal() {
                true
            } else {
                LAST_ERRNO.store(25, Ordering::Relaxed); // ENOTTY
                std::io::stderr().is_terminal()
            }
        } else {
            mode == "always"
        }
    })
}

/// Every `report()`/`warn()`/`error()` passes through report_pretty,
/// which runs the one-time color probe.
fn report_probe() {
    let _ = setup_color();
}

/// perl `die` exit status: `$!` when nonzero, else 255.
fn die_exit() -> ! {
    let n = LAST_ERRNO.load(Ordering::Relaxed);
    std::process::exit(if n != 0 { n } else { 255 });
}

fn io_err_str(e: &io::Error) -> String {
    record_errno(e);
    let s = e.to_string();
    match s.find(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// `report(REPORT_ERROR, ...)` + `die` → "prog: error: msg" on
/// stderr, exit status `$!` (ENOTTY after the first report's -t probe,
/// or the last failed syscall's errno).
pub fn die_error(prog: &str, msg: &str) -> ! {
    report_probe();
    eprintln!("{}: error: {}", prog, msg);
    die_exit();
}

/// `syserr` — appends `: $!` (strerror of the last failed syscall).
pub fn die_syserr(prog: &str, msg: &str, e: &io::Error) -> ! {
    die_error(prog, &format!("{}: {}", msg, io_err_str(e)));
}

/// `warning()` — "prog: warning: msg" on stderr, execution continues.
pub fn warn(prog: &str, msg: &str) {
    report_probe();
    eprintln!("{}: warning: {}", prog, msg);
}

/// `usageerr()` — error line, blank line, help hint; exit 2.
pub fn usageerr(prog: &str, msg: &str) -> ! {
    eprintln!("{}: error: {}", prog, msg);
    eprintln!();
    eprintln!("Use --help for program usage information.");
    std::process::exit(2);
}

// ---------------------------------------------------------------------
// Dpkg::Dist::Files — debian/files list parsing
// ---------------------------------------------------------------------

/// One entry of a `debian/files`-style list.
#[derive(Debug, Clone)]
pub struct DistFile {
    pub filename: String,
    pub section: String,
    pub priority: String,
    /// `k => v`; `None` reproduces perl's undef from an odd attr list.
    pub attrs: BTreeMap<String, Option<String>>,
    // parsed from the common <name>_<version>_<arch>.<type> pattern
    pub package: Option<String>,
    pub version: Option<String>,
    pub arch: Option<String>,
    pub package_type: Option<String>,
}

/// filename pattern 1 (Dpkg::Dist::Files::parse_filename):
/// `^(([-+:.0-9a-z]+)_([^_]+)_([-\w]+)\.([a-z0-9.]+))$`
fn parse_common_filename(fn_: &str) -> Option<DistFile> {
    let (name, rest) = fn_.split_once('_')?;
    let (version, tail) = rest.split_once('_')?;
    if version.is_empty() {
        return None;
    }
    let (arch_, ext) = tail.split_once('.')?;
    // The whole match must consume the string: arch/ext cannot contain
    // '.'/'_" splits already guarantee shape; verify charsets.
    let name_ok = !name.is_empty()
        && name
            .bytes()
            .all(|b| matches!(b, b'-' | b'+' | b':' | b'.' | b'0'..=b'9' | b'a'..=b'z'));
    let arch_ok = !arch_.is_empty()
        && !arch_.contains('.')
        && arch_
            .bytes()
            .all(|b| b == b'-' || b == b'_' || b.is_ascii_alphanumeric());
    let ext_ok = !ext.is_empty()
        && ext
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.');
    // version is [^_]+ — non-empty, already guaranteed by split_once.
    if !(name_ok && arch_ok && ext_ok) {
        return None;
    }
    Some(DistFile {
        filename: fn_.to_string(),
        section: String::new(),
        priority: String::new(),
        attrs: BTreeMap::new(),
        package: Some(name.to_string()),
        version: Some(version.to_string()),
        arch: Some(arch_.to_string()),
        package_type: Some(ext.to_string()),
    })
}

/// filename pattern 2: bare `[-+:.,_0-9a-zA-Z~]+`
fn parse_plain_filename(fn_: &str) -> Option<DistFile> {
    if !fn_.is_empty() && fn_.bytes().all(|b| {
        matches!(
            b,
            b'-' | b'+' | b':' | b'.' | b',' | b'_' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' | b'~'
        )
    }) {
        Some(DistFile {
            filename: fn_.to_string(),
            section: String::new(),
            priority: String::new(),
            attrs: BTreeMap::new(),
            package: None,
            version: None,
            arch: None,
            package_type: None,
        })
    } else {
        None
    }
}

fn parse_filename(fn_: &str) -> Option<DistFile> {
    parse_common_filename(fn_).or_else(|| parse_plain_filename(fn_))
}

/// A loaded files list: entries in file order plus the unique count
/// (`$count` in Dpkg::Dist::Files::load — duplicates are warned and
/// skipped).
#[derive(Debug, Default)]
pub struct FilesList {
    pub files: Vec<DistFile>,
    /// filename -> index into `files` (first occurrence wins).
    pub by_name: HashMap<String, usize>,
    pub count: usize,
    /// `warning()` messages emitted while loading, in order.
    pub warnings: Vec<String>,
}

/// `^([0-9a-z-]+)=\S+$` attr token check.
fn attr_token_ok(tok: &str) -> bool {
    let Some(eq) = tok.find('=') else {
        return false;
    };
    let (k, v) = tok.split_at(eq);
    // key [0-9a-z-]+, value \S+ (v includes the '=' so len>1)
    !k.is_empty()
        && k.bytes()
            .all(|b| b == b'-' || b.is_ascii_digit() || b.is_ascii_lowercase())
        && v.len() > 1
}

/// Why a files-list line was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilesLineErr {
    /// the `^(\S+) (\S+) (\S+)(attrs)*$` shape did not match
    Malformed,
    /// shape matched but `parse_filename` rejected the name
    BadName,
}

/// Parse one files-list line:
/// `^(\S+) (\S+) (\S+)((?:\s+[0-9a-z-]+=\S+)*)$`
fn parse_files_line(line: &str) -> Result<DistFile, FilesLineErr> {
    // literal single spaces separate the first three fields
    let Some((fname, rest)) = line.split_once(' ') else {
        return Err(FilesLineErr::Malformed);
    };
    let Some((section, rest)) = rest.split_once(' ') else {
        return Err(FilesLineErr::Malformed);
    };
    let (priority, attrs_str) = match rest.find(' ') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    // perl `(\S+)` fields reject any whitespace, including \r\n tails
    // left behind by chomp on CRLF input.
    if fname.is_empty()
        || section.is_empty()
        || priority.is_empty()
        || [fname, section, priority]
            .iter()
            .any(|t| t.chars().any(|c| c.is_whitespace()))
    {
        return Err(FilesLineErr::Malformed);
    }
    // attrs_str must be "" or a sequence of \s+[0-9a-z-]+=\S+ groups
    if !attrs_str.is_empty() {
        let mut s = attrs_str;
        loop {
            // must start with whitespace run
            let ws_end = s
                .char_indices()
                .find(|(_, c)| !c.is_whitespace())
                .map(|(i, _)| i)
                .unwrap_or(s.len());
            if ws_end == 0 {
                return Err(FilesLineErr::Malformed);
            }
            s = &s[ws_end..];
            let tok_end = s.find(char::is_whitespace).unwrap_or(s.len());
            let tok = &s[..tok_end];
            if !attr_token_ok(tok) {
                return Err(FilesLineErr::Malformed);
            }
            s = &s[tok_end..];
            if s.is_empty() {
                break;
            }
            // A following group requires \s+ then a token; a
            // whitespace-only tail cannot match -> malformed.
            if s.chars().all(|c| c.is_whitespace()) {
                return Err(FilesLineErr::Malformed);
            }
        }
    }
    let mut f = parse_filename(fname).ok_or(FilesLineErr::BadName)?;
    f.section = section.to_string();
    f.priority = priority.to_string();
    // attrs: `map { split /=/ } split ' ', $attrs` — perl split drops
    // trailing empty fields, the flattened list pairs into a hash, and
    // an odd trailing key gets undef (warns on output).
    let mut flat: Vec<&str> = Vec::new();
    for tok in attrs_str.split_whitespace() {
        let mut parts: Vec<&str> = tok.split('=').collect();
        while parts.last() == Some(&"") {
            parts.pop();
        }
        flat.extend(parts);
    }
    let mut i = 0;
    while i < flat.len() {
        let val = flat.get(i + 1).map(|v| v.to_string());
        f.attrs.insert(flat[i].to_string(), val);
        i += 2;
    }
    Ok(f)
}

/// Result-carrying variant: Err(msg) = `error()` die inside load.
pub fn load_files_text(text: &str) -> Result<FilesList, String> {
    let mut out = FilesList::default();
    if text.is_empty() {
        return Ok(out);
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    if text.ends_with('\n') {
        lines.pop();
    }
    for (i, line) in lines.iter().enumerate() {
        let line = *line;
        match parse_files_line(line) {
            Ok(f) => {
                if out.by_name.contains_key(&f.filename) {
                    out.warnings.push(format!(
                        "duplicate files list entry for file {} (line {})",
                        f.filename,
                        i + 1
                    ));
                } else {
                    out.count += 1;
                    out.by_name.insert(f.filename.clone(), out.files.len());
                    out.files.push(f);
                }
            }
            Err(FilesLineErr::Malformed) => {
                return Err(format!(
                    "badly formed line in files list file, line {}",
                    i + 1
                ));
            }
            Err(FilesLineErr::BadName) => {
                return Err(format!(
                    "badly formed file name in files list file, line {}",
                    i + 1
                ));
            }
        }
    }
    Ok(out)
}

/// `Dpkg::Interface::Storable::load` + `Compression::FileHandle`:
/// '-' reads stdin raw; a compression extension (.gz/.bz2/.lzma/.xz)
/// pipes through the matching external decompressor (whose diagnostics
/// go to our stderr, like the reference's inherited child stderr); a
/// directory reads as empty (perl `readline` on a dir fh fails
/// silently); anything else is read verbatim.
pub fn load_files(path: &str) -> Result<FilesList, String> {
    if path == "-" {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut std::io::stdin().lock(), &mut buf)
            .map_err(|e| format!("cannot read {}: {}", path, io_err_str(&e)))?;
        return load_files_text(&String::from_utf8_lossy(&buf));
    }
    let p = Path::new(path);
    if p.is_dir() {
        // perl `open` succeeds on a directory and `readline` yields
        // nothing, but `close($fh)` fails EISDIR → syserr dies here,
        // before the caller's count check.
        let e = match fs::read(p) {
            Err(e) => e,
            Ok(_) => io::Error::from_raw_os_error(21), // EISDIR on Linux
        };
        return Err(format!("cannot close {}: {}", path, io_err_str(&e)));
    }
    let comp = compression_for(path);
    let bytes = if let Some(comp) = comp {
        decompress_file(path, comp)?
    } else {
        match fs::read(p) {
            Ok(b) => b,
            Err(e) => {
                return Err(format!("cannot read {}: {}", path, io_err_str(&e)));
            }
        }
    };
    load_files_text(&String::from_utf8_lossy(&bytes))
}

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

/// Spawn the decompressor like `Compression::FileHandle` does: the
/// child re-opens nothing itself — we feed it the file on stdin and
/// inherit its stderr so its diagnostics match the reference.
fn decompress_file(path: &str, comp: &str) -> Result<Vec<u8>, String> {
    use std::process::{Command, Stdio};
    let f = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            return Err(format!("cannot read {}: {}", path, io_err_str(&e)));
        }
    };
    let mut cmd = decompressor_cmd(comp);
    let prog0 = cmd.remove(0);
    let mut child = Command::new(&prog0)
        .args(&cmd)
        .stdin(Stdio::from(f))
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn();
    let mut out = Vec::new();
    match &mut child {
        Ok(c) => {
            if let Some(mut so) = c.stdout.take() {
                use std::io::Read;
                let _ = so.read_to_end(&mut out);
            }
            let _ = c.wait();
        }
        Err(e) => {
            // exec failure happens in the forked child in the
            // reference: it prints its own diagnostic and the parent
            // sees an empty stream.
            eprintln!("{}: {}", prog0, e);
            record_errno(e);
        }
    }
    Ok(out)
}

/// Sorted iteration order of `get_files` (sort keys %files).
pub fn sorted_files(list: &FilesList) -> Vec<&DistFile> {
    let mut v: Vec<&DistFile> = list.files.iter().collect();
    v.sort_by(|a, b| a.filename.cmp(&b.filename));
    v
}

// ---------------------------------------------------------------------
// checksums (Dpkg::Checksums)
// ---------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ChecksumEntry {
    pub name: String,
    pub size: u64,
    pub md5: String,
    pub sha1: String,
    pub sha256: String,
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash3(data: &[u8]) -> (String, String, String) {
    let mut m = Md5::new();
    m.update(data);
    let mut s1 = Sha1::new();
    s1.update(data);
    let mut s2 = Sha256::new();
    s2.update(data);
    (
        hex_lower(&m.finalize()),
        hex_lower(&s1.finalize()),
        hex_lower(&s2.finalize()),
    )
}

/// `$ck->{files}` array + `size`/`checksums` maps: insertion-ordered
/// unique keys, size re-validation on duplicate add.
#[derive(Default)]
pub struct Checksums {
    pub order: Vec<String>,
    pub entries: HashMap<String, ChecksumEntry>,
}

impl Checksums {
    /// `add_from_file($path, key => $key)`.
    /// Errors: "cannot fstat file %s: %s" / "cannot open file %s: %s" /
    /// "file %s has size %u instead of expected %u".
    pub fn add_from_path(&mut self, path: &Path, key: &str) -> Result<(), String> {
        let meta = fs::metadata(path)
            .map_err(|e| format!("cannot fstat file {}: {}", path.display(), io_err_str(&e)))?;
        let size = meta.len();
        if let Some(old) = self.entries.get(key) {
            if old.size != size {
                return Err(format!(
                    "file {} has size {} instead of expected {}",
                    path.display(),
                    size,
                    old.size
                ));
            }
        } else {
            self.order.push(key.to_string());
        }
        let data = fs::read(path)
            .map_err(|e| format!("cannot open file {}: {}", path.display(), io_err_str(&e)))?;
        let (md5, sha1, sha256) = hash3(&data);
        self.entries.insert(
            key.to_string(),
            ChecksumEntry {
                name: key.to_string(),
                size,
                md5,
                sha1,
                sha256,
            },
        );
        Ok(())
    }

    /// `export_to_string($alg)`: "\n sum size file" per file, in
    /// insertion order.
    pub fn export(&self, alg: u8) -> String {
        let mut res = String::new();
        for name in &self.order {
            let Some(e) = self.entries.get(name) else {
                continue;
            };
            let sum = match alg {
                0 => &e.md5,
                1 => &e.sha1,
                _ => &e.sha256,
            };
            res.push_str(&format!("\n{} {} {}", sum, e.size, e.name));
        }
        res
    }
}

// ---------------------------------------------------------------------
// control file (first stanza) — Dpkg::Control::Info::get_source
// ---------------------------------------------------------------------

/// First-stanza deb822 fields of a control file.
pub fn parse_control_fields(text: &str) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut last: Option<usize> = None;
    for line in text.lines() {
        if line.trim().is_empty() {
            break; // end of first stanza
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(i) = last {
                let _ = i;
                fields[last.unwrap()].1.push(' ');
                fields[last.unwrap()].1.push_str(line.trim_end());
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            fields.push((k.trim().to_string(), v.trim().to_string()));
            last = Some(fields.len() - 1);
        }
    }
    fields
}

fn field<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

// ---------------------------------------------------------------------
// environment / vendor / date / arch
// ---------------------------------------------------------------------

/// Whitelist of environment variables recorded in .buildinfo
/// (`get_build_env_allowed` in Dpkg::BuildInfo).
pub const ENV_ALLOWED: &[&str] = &[
    "CC",
    "CPP",
    "CXX",
    "OBJC",
    "OBJCXX",
    "PC",
    "FC",
    "M2C",
    "AS",
    "LD",
    "AR",
    "RANLIB",
    "MAKE",
    "AWK",
    "LEX",
    "YACC",
    "ASFLAGS",
    "ASFLAGS_FOR_BUILD",
    "CFLAGS",
    "CFLAGS_FOR_BUILD",
    "CPPFLAGS",
    "CPPFLAGS_FOR_BUILD",
    "CXXFLAGS",
    "CXXFLAGS_FOR_BUILD",
    "OBJCFLAGS",
    "OBJCFLAGS_FOR_BUILD",
    "OBJCXXFLAGS",
    "OBJCXXFLAGS_FOR_BUILD",
    "DFLAGS",
    "DFLAGS_FOR_BUILD",
    "FFLAGS",
    "FFLAGS_FOR_BUILD",
    "LDFLAGS",
    "LDFLAGS_FOR_BUILD",
    "ARFLAGS",
    "MAKEFLAGS",
    "LD_LIBRARY_PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LC_NUMERIC",
    "LC_TIME",
    "LC_COLLATE",
    "LC_MONETARY",
    "LC_MESSAGES",
    "LC_PAPER",
    "LC_NAME",
    "LC_ADDRESS",
    "LC_TELEPHONE",
    "LC_MEASUREMENT",
    "LC_IDENTIFICATION",
    "DEB_BUILD_OPTIONS",
    "DEB_BUILD_PROFILES",
    "DEB_VENDOR",
    "DPKG_ROOT",
    "DPKG_ADMINDIR",
    "DPKG_DATADIR",
    "DPKG_ORIGINS_DIR",
    "DPKG_GENSYMBOLS_CHECK_LEVEL",
    "SOURCE_DATE_EPOCH",
];

// ---------------------------------------------------------------------
// Dpkg::Vendor — origins files + builtin hooks
// ---------------------------------------------------------------------

fn origins_dir() -> PathBuf {
    PathBuf::from(std::env::var("DPKG_ORIGINS_DIR").unwrap_or_else(|_| "/etc/dpkg/origins".into()))
}

/// `get_vendor_file` name candidates: non-alnum runs -> '-', then
/// lc / as-is / ucfirst-lc / ucfirst (obsolete fallbacks omitted —
/// they only apply to pre-1.22 naming).
fn vendor_file_candidates(vendor: &str) -> Vec<String> {
    let sep: String = vendor
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let mut names = vec![
        sep.to_lowercase(),
        sep.clone(),
        {
            let mut c = sep.clone();
            if let Some(f) = c.get_mut(0..1) {
                f.make_ascii_uppercase();
            }
            c
        },
        {
            let mut c = sep.to_lowercase();
            if let Some(f) = c.get_mut(0..1) {
                f.make_ascii_uppercase();
            }
            c
        },
    ];
    names.dedup();
    names
}

/// `get_vendor_info($name)` → parsed fields of the first existing
/// candidate file; None when absent.
fn vendor_info_fields(name: &str) -> Option<Vec<(String, String)>> {
    let dir = origins_dir();
    for cand in vendor_file_candidates(name) {
        let p = dir.join(&cand);
        if p.exists() {
            let text = fs::read_to_string(&p).ok()?;
            return Some(parse_control_fields(&text));
        }
    }
    None
}

fn vendor_field(fields: &[(String, String)], name: &str) -> Option<String> {
    fields
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.clone())
}

/// `get_current_vendor`: DEB_VENDOR file first, then origins/default;
/// returns the `Vendor` field. None when unresolvable.
pub fn current_vendor() -> Option<String> {
    if let Ok(v) = std::env::var("DEB_VENDOR") {
        if let Some(f) = vendor_info_fields(&v) {
            if let Some(vendor) = vendor_field(&f, "Vendor") {
                return Some(vendor);
            }
        }
    }
    vendor_info_fields("default").and_then(|f| vendor_field(&f, "Vendor"))
}

/// Which builtin hook family applies: modules Debian/Ubuntu/Devuan all
/// derive from Dpkg::Vendor::Debian; every other vendor gets
/// Dpkg::Vendor::Default (empty hooks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VendorFamily {
    Debian,
    Default,
}

/// `get_vendor_object` module name for a vendor string: split on
/// non-alnum, ucfirst each part, join (e.g. "Ubuntu" -> "Ubuntu").
fn vendor_module_name(vendor: &str) -> String {
    vendor
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut c = p.to_lowercase();
            if let Some(f) = c.get_mut(0..1) {
                f.make_ascii_uppercase();
            }
            c
        })
        .collect()
}

fn vendor_family() -> VendorFamily {
    let Some(vendor) = current_vendor() else {
        return VendorFamily::Default;
    };
    match vendor_module_name(&vendor).as_str() {
        // Dpkg::Vendor::{Debian,Ubuntu,Devuan} derive from Debian
        "Debian" | "Ubuntu" | "Devuan" => VendorFamily::Debian,
        _ => VendorFamily::Default,
    }
}

/// `run_vendor_hook('builtin-build-depends')`.
fn builtin_build_depends() -> Vec<String> {
    match vendor_family() {
        VendorFamily::Debian => vec!["build-essential:native".to_string()],
        VendorFamily::Default => Vec::new(),
    }
}

/// `run_vendor_hook('builtin-system-build-paths')`.
fn system_build_paths() -> Vec<String> {
    match vendor_family() {
        VendorFamily::Debian => vec!["/build/".to_string()],
        VendorFamily::Default => Vec::new(),
    }
}

/// `get_current_vendor` → Build-Origin field value.
pub fn build_origin() -> Option<String> {
    current_vendor()
}

/// `get_build_date`: `strftime('%a, %d %b %Y %T %z', localtime)` LC_TIME=C.
pub fn build_date() -> String {
    if let Ok(o) = std::process::Command::new("date")
        .arg("-R")
        .env("LC_ALL", "C")
        .output()
    {
        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if o.status.success() && !s.is_empty() {
            return s;
        }
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    rfc2822_from_unix(secs as i64)
}

fn rfc2822_from_unix(t: i64) -> String {
    let days = t.div_euclid(86400);
    let secs = t.rem_euclid(86400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let (hh, mm, ss) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    const WD: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MO: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let wd = WD[days.rem_euclid(7) as usize];
    format!(
        "{wd}, {d:02} {} {year} {hh:02}:{mm:02}:{ss:02} +0000",
        MO[(m - 1) as usize]
    )
}

/// `Dpkg::Version->new($v)->as_string(omit_epoch => 1)`.
pub fn omit_epoch(version: &str) -> String {
    let b = version.as_bytes();
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i > 0 && i < b.len() && b[i] == b':' {
        version[i + 1..].to_string()
    } else {
        version.to_string()
    }
}

// ---------------------------------------------------------------------
// Dpkg::Deps::Simple parsing (build_dep flavour for Build-Depends,
// plain flavour for runtime Depends/Provides)
// ---------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DepSimple {
    pub package: String,
    pub archqual: Option<String>,
    pub arches: Option<String>,   // raw [...] content
    pub profiles: Option<String>, // raw <...><...> content
}

fn is_name_start(c: u8) -> bool {
    c.is_ascii_alphanumeric()
}
fn is_name_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'+' || c == b'.' || c == b'-'
}

/// `Dpkg::Deps::Simple::parse_string` — full-string match or failure.
/// `build_dep` allows the `:native` arch qualifier.
pub fn parse_dep_simple(dep: &str, build_dep: bool) -> Option<DepSimple> {
    let b = dep.as_bytes();
    let mut i = 0;
    // ^\s*
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    // package name [a-zA-Z0-9][a-zA-Z0-9+.-]*
    if i >= b.len() || !is_name_start(b[i]) {
        return None;
    }
    let start = i;
    i += 1;
    while i < b.len() && is_name_char(b[i]) {
        i += 1;
    }
    let package = dep[start..i].to_string();
    // optional :arch [a-zA-Z0-9][a-zA-Z0-9-]*
    let mut archqual = None;
    if i < b.len() && b[i] == b':' {
        let mut j = i + 1;
        if j < b.len() && is_name_start(b[j]) {
            j += 1;
            while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'-') {
                j += 1;
            }
            let a = &dep[i + 1..j];
            if a == "native" && !build_dep {
                return None;
            }
            archqual = Some(a.to_string());
            i = j;
        }
        // ':' not followed by valid arch → the optional group simply
        // doesn't match; continue (regex backtracks to no-archqual).
    }
    // optional \s*\(\s*(rel)\s*(ver)\s*\)
    let mut j = i;
    while j < b.len() && b[j].is_ascii_whitespace() {
        j += 1;
    }
    if j < b.len() && b[j] == b'(' {
        j += 1;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        // relation: <<|<=|=|>=|>>|<|>
        let rel_ok = ["<<", "<=", ">=", ">>", "=", "<", ">"]
            .iter()
            .any(|r| dep[j..].starts_with(r));
        if rel_ok {
            let rel_len = ["<<", "<=", ">=", ">>", "=", "<", ">"]
                .iter()
                .find(|r| dep[j..].starts_with(**r))
                .unwrap()
                .len();
            j += rel_len;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            // version [^)\s]+
            let vstart = j;
            while j < b.len() && b[j] != b')' && !b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j > vstart {
                while j < b.len() && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < b.len() && b[j] == b')' {
                    j += 1;
                    i = j;
                }
            }
        }
    }
    // optional \s*\[([^\]]+)\]
    let mut j = i;
    while j < b.len() && b[j].is_ascii_whitespace() {
        j += 1;
    }
    if j < b.len() && b[j] == b'[' {
        if let Some(close) = dep[j + 1..].find(']') {
            let inner = &dep[j + 1..j + 1 + close];
            if !inner.is_empty() {
                // arches = [ debarch_list_parse(inner) ] — validated later
                // by the caller (illegal arch → error()).
                i = j + 1 + close + 1;
                // stash raw arches; continue to profiles
                let mut k = i;
                while k < b.len() && b[k].is_ascii_whitespace() {
                    k += 1;
                }
                // profiles: one or more \s*<[^>]+>
                let mut pstart = None;
                let mut pend = k;
                let mut ok = true;
                let mut cur = k;
                loop {
                    let mut m = cur;
                    while m < b.len() && b[m].is_ascii_whitespace() {
                        m += 1;
                    }
                    if m < b.len() && b[m] == b'<' {
                        if let Some(c2) = dep[m + 1..].find('>') {
                            let inner2 = &dep[m + 1..m + 1 + c2];
                            if inner2.is_empty() {
                                ok = false;
                                break;
                            }
                            if pstart.is_none() {
                                pstart = Some(m);
                            }
                            pend = m + 1 + c2 + 1;
                            cur = pend;
                            continue;
                        }
                    }
                    break;
                }
                if !ok {
                    return None;
                }
                if let Some(ps) = pstart {
                    // must reach end (only trailing ws allowed)
                    let mut e = pend;
                    while e < b.len() && b[e].is_ascii_whitespace() {
                        e += 1;
                    }
                    if e != b.len() {
                        return None;
                    }
                    return Some(DepSimple {
                        package,
                        archqual,
                        arches: Some(inner.to_string()),
                        profiles: Some(dep[ps..pend].to_string()),
                    });
                }
                // no profiles: must be at end
                let mut e = i;
                while e < b.len() && b[e].is_ascii_whitespace() {
                    e += 1;
                }
                if e != b.len() {
                    return None;
                }
                return Some(DepSimple {
                    package,
                    archqual,
                    arches: Some(inner.to_string()),
                    profiles: None,
                });
            }
        }
    }
    // no arches — check profiles directly
    let mut k = i;
    while k < b.len() && b[k].is_ascii_whitespace() {
        k += 1;
    }
    if k < b.len() && b[k] == b'<' {
        let mut pstart = Some(k);
        let mut pend = k;
        let mut cur = k;
        loop {
            let mut m = cur;
            while m < b.len() && b[m].is_ascii_whitespace() {
                m += 1;
            }
            if m < b.len() && b[m] == b'<' {
                if let Some(c2) = dep[m + 1..].find('>') {
                    if m + 1 + c2 == m + 1 {
                        return None; // empty <>
                    }
                    pend = m + 1 + c2 + 1;
                    cur = pend;
                    continue;
                }
            }
            break;
        }
        let _ = pstart.take();
        let mut e = pend;
        while e < b.len() && b[e].is_ascii_whitespace() {
            e += 1;
        }
        if e != b.len() {
            return None;
        }
        return Some(DepSimple {
            package,
            archqual,
            arches: None,
            profiles: Some(dep[k..pend].to_string()),
        });
    }
    // trailing: only whitespace allowed
    let mut e = i;
    while e < b.len() && b[e].is_ascii_whitespace() {
        e += 1;
    }
    if e != b.len() {
        return None;
    }
    Some(DepSimple {
        package,
        archqual,
        arches: None,
        profiles: None,
    })
}

/// `debarch_is_illegal` (non-positive): `^!?[a-zA-Z0-9][a-zA-Z0-9-]*$`.
fn arch_legal(item: &str) -> bool {
    let b = item.strip_prefix('!').unwrap_or(item);
    let bytes = b.as_bytes();
    !b.is_empty()
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'-')
}

/// `debarch_list_parse` legality: every item must be a legal arch
/// (or `!arch` negation). Illegal → error() die upstream; we surface
/// the item list for the caller to validate with arch tables.
pub fn arches_list(inner: &str) -> Vec<String> {
    inner.split_whitespace().map(|s| s.to_string()).collect()
}

/// `parse_build_profiles` + `evaluate_restriction_formula`:
/// `<a b> <!c>` → (a AND b) OR (NOT c).
pub fn profiles_concerned(raw: &str, profiles: &[String]) -> bool {
    // strip one outer <...> (greedy)
    let s = raw.trim();
    let inner = if s.starts_with('<') && s.ends_with('>') {
        &s[1..s.len() - 1]
    } else {
        s
    };
    // split /\s*>\s+<\s*/ into conjunction groups
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut cur = String::new();
    let bytes = inner.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'>' {
            // lookahead \s+<\s*
            let mut j = i + 1;
            let mut ws = 0;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
                ws += 1;
            }
            if ws >= 1 && j < bytes.len() && bytes[j] == b'<' {
                let mut k = j + 1;
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                groups.push(cur.split_whitespace().map(|x| x.to_string()).collect());
                cur.clear();
                i = k;
                continue;
            }
        }
        cur.push(bytes[i] as char);
        i += 1;
    }
    groups.push(cur.split_whitespace().map(|x| x.to_string()).collect());
    // DNF evaluate
    'group: for g in &groups {
        for r in g {
            let (neg, prof) = match r.strip_prefix('!') {
                Some(p) => (true, p),
                None => (false, r.as_str()),
            };
            let found = profiles.iter().any(|p| p == prof);
            if found == neg {
                continue 'group;
            }
        }
        return true;
    }
    false
}

/// `deps_parse` for our name-extraction use: returns the flat list of
/// (package, archqual) for every OR alternative of every AND member,
/// after reduce_arch/reduce_profiles filtering.
/// `Err("")` = parse failure already warned (deps_parse returned undef);
/// `Err(msg)` = fatal `error()` (illegal arch) the caller must die on.
pub fn dep_names_full(
    dep_str: &str,
    prog: &str,
    build_dep: bool,
    reduce: bool,
    host_arch: &str,
    build_profiles: &[String],
) -> Result<Vec<(String, Option<String>)>, String> {
    // $dep_line =~ s/\s*[\r\n]\s*/ /g; then trim — each newline
    // (\s includes \n itself, so runs collapse) plus surrounding
    // whitespace becomes a single space.
    let mut dep_line = String::with_capacity(dep_str.len());
    let mut it = dep_str.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\n' || c == '\r' {
            while dep_line.ends_with(|ch: char| ch.is_whitespace()) {
                dep_line.pop();
            }
            while matches!(it.peek(), Some('\n') | Some('\r') | Some(' ') | Some('\t')) {
                it.next();
            }
            dep_line.push(' ');
        } else {
            dep_line.push(c);
        }
    }
    let dep_line = dep_line.trim().to_string();
    if dep_line.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    // split /\s*,\s*/m — commas with surrounding ws
    for dep_and in split_commas(&dep_line) {
        let mut or_list: Vec<DepSimple> = Vec::new();
        // split /\s*\|\s*/m
        for dep_or in split_pipes(&dep_and) {
            let Some(mut d) = parse_dep_simple(&dep_or, build_dep) else {
                warn(prog, &format!("can't parse dependency {}", dep_or));
                return Err(String::new());
            };
            if reduce {
                // reduce_arch(host_arch)
                if let Some(arches_raw) = &d.arches {
                    let items = arches_list(arches_raw);
                    // debarch_list_parse: every item must match
                    // ^!?[a-zA-Z0-9][a-zA-Z0-9-]*$ else error() die.
                    for it in &items {
                        if !arch_legal(it) {
                            return Err(format!(
                                "'{}' is not a legal architecture in list '{}'",
                                it, arches_raw
                            ));
                        }
                    }
                    if !arch::arch_is_concerned(host_arch, &items) {
                        continue; // dep reset → not concerned
                    }
                }
                // reduce_profiles
                if let Some(prof) = &d.profiles {
                    if !profiles_concerned(prof, build_profiles) {
                        continue;
                    }
                }
            }
            d.arches = None;
            d.profiles = None;
            or_list.push(d);
        }
        out.extend(or_list.into_iter().map(|d| (d.package, d.archqual)));
    }
    Ok(out)
}

/// split /\s*,\s*/ — leading/trailing ws around each comma eaten.
fn split_commas(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ',' {
            let t = cur.trim_end().to_string();
            out.push(t);
            cur.clear();
            i += 1;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
        } else {
            cur.push(chars[i]);
            i += 1;
        }
    }
    out.push(cur.trim_end().to_string());
    out
}

/// split /\s*\|\s*/m — same trimming around pipes.
fn split_pipes(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '|' {
            out.push(cur.trim_end().to_string());
            cur.clear();
            i += 1;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
        } else {
            cur.push(chars[i]);
            i += 1;
        }
    }
    out.push(cur.trim_end().to_string());
    out
}

// ---------------------------------------------------------------------
// installed package database (parse_status port)
// ---------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct StatusPkg {
    pub name: String,
    pub version: String,
    pub arch: String,
    /// raw Depends/Pre-Depends field values (deps_concat'd later).
    pub deps: Vec<String>,
}

#[derive(Default)]
pub struct StatusDb {
    /// name -> installed instances in status-file order.
    pub pkgs: BTreeMap<String, Vec<StatusPkg>>,
    /// "name:arch" -> concatenated dep field values (last stanza wins).
    pub depends: HashMap<String, Vec<String>>,
    /// virtual name -> provider package names (file order, dups kept).
    pub provides: BTreeMap<String, Vec<String>>,
    /// Essential: yes package names in file order.
    pub essential: Vec<String>,
}

/// First-line capture `^Field: (.*)$` within a paragraph.
fn stanza_field(text: &str, name: &str) -> Option<String> {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(name) {
            if let Some(v) = rest.strip_prefix(": ") {
                // ^Field: (.*)$ — the value is the rest of THIS line.
                return Some(v.to_string());
            }
        }
    }
    None
}

/// `parse_status($admindir/status)`.
pub fn parse_status(prog: &str, admindir: &Path) -> StatusDb {
    let path = admindir.join("status");
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => die_syserr(prog, &format!("cannot open {}", path.display()), &e),
    };
    let mut db = StatusDb::default();
    // paragraph mode: stanzas separated by blank lines
    for stanza in text.split("\n\n") {
        // /^Status: .*ok installed$/m — line starts "Status: " and
        // ends with "ok installed" (.* can match anything incl. the
        // "ok installed" suffix itself).
        let installed = stanza.lines().any(|l| {
            l.strip_prefix("Status: ")
                .map(|v| v.ends_with("ok installed"))
                .unwrap_or(false)
        });
        if !installed {
            continue;
        }
        let Some(package) = stanza_field(stanza, "Package") else {
            continue;
        };
        let version = stanza_field(stanza, "Version").unwrap_or_default();
        let arch_ = stanza_field(stanza, "Architecture").unwrap_or_default();
        let multiarch = stanza_field(stanza, "Multi-Arch");
        let _ = multiarch;

        if stanza_field(stanza, "Essential").as_deref() == Some("yes") {
            db.essential.push(package.clone());
        }

        // Provides → virtual packages (deps_parse reduce_arch union)
        if let Some(prov) = stanza_field(stanza, "Provides") {
            let host = arch::get_host_arch();
            if let Ok(deps) = dep_names_full(&prov, prog, false, true, &host, &[]) {
                for (name, _) in deps {
                    db.provides.entry(name).or_default().push(package.clone());
                }
            }
        }

        // Pre-Depends / Depends raw values → depends{"name:arch"}
        let mut dep_vals: Vec<String> = Vec::new();
        for dt in ["Pre-Depends", "Depends"] {
            if let Some(v) = stanza_field(stanza, dt) {
                dep_vals.push(v);
            }
        }
        let key = format!("{}:{}", package, arch_);
        db.depends.insert(key, dep_vals.clone());

        db.pkgs.entry(package.clone()).or_default().push(StatusPkg {
            name: package,
            version,
            arch: arch_,
            deps: dep_vals,
        });
    }
    db
}

// ---------------------------------------------------------------------
// collect_installed_builddeps port
// ---------------------------------------------------------------------

pub struct ClosureDep {
    /// bare package name (sort key component)
    sort_name: String,
    version: String,
    /// rendered "name[:arch] (= version)"
    text: String,
}

/// Active build profiles: DEB_BUILD_PROFILES split on ' ', then the
/// vendor `update-buildprofiles` hook. Ubuntu prepends 'noudeb'
/// unless noudeb/!noudeb is already present (and strips '!noudeb').
fn build_profiles() -> Vec<String> {
    let mut profiles: Vec<String> = std::env::var("DEB_BUILD_PROFILES")
        .map(|v| v.split_whitespace().map(|s| s.to_string()).collect())
        .unwrap_or_default();
    // The Ubuntu module overrides update-buildprofiles even though it
    // derives from Debian — check the module name directly.
    if current_vendor()
        .map(|v| vendor_module_name(&v) == "Ubuntu")
        .unwrap_or(false)
    {
        if !profiles.iter().any(|p| p == "noudeb" || p == "!noudeb") {
            profiles.insert(0, "noudeb".to_string());
        } else {
            profiles.retain(|p| p != "!noudeb");
        }
    }
    profiles
}

/// `append_deps` + the closure walk + AND sort.
/// Returns rendered deps in sorted order.
pub fn installed_build_depends(
    prog: &str,
    control_fields: &[(String, String)],
    build: BuildTypes,
    admindir: &Path,
) -> Vec<ClosureDep> {
    let db = parse_status(prog, admindir);
    let host_arch = arch::get_host_arch();
    let profiles = build_profiles();

    // ---- seed queue: essential pkgs, builtin build-depends, control ----
    let mut queue: Vec<String> = Vec::new();
    let push_deps = |queue: &mut Vec<String>,
                     s: &str,
                     prog: &str,
                     host: &str,
                     profiles: &[String]|
     -> Result<(), String> {
        match dep_names_full(s, prog, true, true, host, profiles) {
            Ok(deps) => {
                for (name, aq) in deps {
                    queue.push(match aq {
                        Some(a) => format!("{}:{}", name, a),
                        None => name,
                    });
                }
                Ok(())
            }
            Err(e) if e.is_empty() => Ok(()),
            Err(e) => Err(e),
        }
    };
    // append_deps(@essential_pkgs, builtin-build-depends, Build-Depends)
    let mut seed_strs: Vec<String> = db.essential.clone();
    seed_strs.extend(builtin_build_depends());
    if let Some(v) = field(control_fields, "Build-Depends") {
        seed_strs.push(v.to_string());
    }
    for s in &seed_strs {
        if let Err(e) = push_deps(&mut queue, s, prog, &host_arch, &profiles) {
            die_error(prog, &e);
        }
    }
    if build.any {
        if let Some(v) = field(control_fields, "Build-Depends-Arch") {
            if let Err(e) = push_deps(&mut queue, v, prog, &host_arch, &profiles) {
                die_error(prog, &e);
            }
        }
    }
    if build.all {
        if let Some(v) = field(control_fields, "Build-Depends-Indep") {
            if let Err(e) = push_deps(&mut queue, v, prog, &host_arch, &profiles) {
                die_error(prog, &e);
            }
        }
    }

    // ---- closure walk (FIFO) ----
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<ClosureDep> = Vec::new();
    let mut qi = 0;
    while qi < queue.len() {
        let pkg_name_q = queue[qi].clone();
        qi += 1;
        if !seen.insert(pkg_name_q.clone()) {
            continue;
        }
        // split on LAST? perl /\A(.*):(.*)\z/ greedy → last colon splits
        let (pkg_name, required_arch) = match pkg_name_q.rfind(':') {
            Some(c) => {
                let (n, a) = pkg_name_q.split_at(c);
                let a = &a[1..];
                let req = if matches!(a, "all" | "any" | "native") {
                    None
                } else {
                    Some(a.to_string())
                };
                (n.to_string(), req)
            }
            None => (pkg_name_q.clone(), None),
        };
        // find installed pkg
        let found = db
            .pkgs
            .get(&pkg_name)
            .and_then(|cands| match &required_arch {
                None => cands.first(),
                Some(req) => cands.iter().find(|p| &p.arch == req),
            });
        // clone data to satisfy borrowck
        let found = found.map(|p| (p.version.clone(), p.arch.clone()));
        if let Some((version, pkg_arch)) = found {
            let qualified_key = format!("{}:{}", pkg_name, pkg_arch);
            let new_deps_str = db
                .depends
                .get(&qualified_key)
                .map(|v| v.join(", "))
                .unwrap_or_default();
            // deps_parse with DEFAULT options (build_dep=0, no reduce)
            let dep_list = dep_names_full(&new_deps_str, prog, false, false, &host_arch, &profiles)
                .unwrap_or_default();
            if required_arch.is_none() {
                out.push(ClosureDep {
                    sort_name: pkg_name.clone(),
                    version: version.clone(),
                    text: format!("{} (= {})", pkg_name, version),
                });
            } else {
                out.push(ClosureDep {
                    sort_name: pkg_name.clone(),
                    version: version.clone(),
                    text: format!("{}:{} (= {})", pkg_name, pkg_arch, version),
                });
                // foreign propagation: dep->{archqual} //= pkg_arch when
                // an installed pkg of dep name has that architecture.
                let mut propagated: Vec<(String, Option<String>)> = Vec::new();
                for (dn, daq) in dep_list {
                    let daq = match daq {
                        Some(a) => Some(a),
                        None => {
                            let has_arch = db
                                .pkgs
                                .get(&dn)
                                .map(|c| c.iter().any(|p| p.arch == pkg_arch))
                                .unwrap_or(false);
                            if has_arch {
                                Some(pkg_arch.clone())
                            } else {
                                None
                            }
                        }
                    };
                    propagated.push((dn, daq));
                }
                for (dn, daq) in propagated {
                    queue.push(match daq {
                        Some(a) => format!("{}:{}", dn, a),
                        None => dn,
                    });
                }
                continue;
            }
            for (dn, daq) in dep_list {
                queue.push(match daq {
                    Some(a) => format!("{}:{}", dn, a),
                    None => dn,
                });
            }
        } else if let Some(providers) = db.provides.get(&pkg_name) {
            for p in providers.clone() {
                queue.push(p);
            }
        }
    }

    // AND->sort: deps_compare = package cmp, relation ordering, then
    // Dpkg::Version compare (all relations here are '=').
    out.sort_by(|a, b| {
        a.sort_name
            .cmp(&b.sort_name)
            .then_with(|| sigmaos_dpkg_parsechangelog::compare_versions(&a.version, &b.version))
    });
    out
}

// ---------------------------------------------------------------------
// build types (Dpkg::BuildTypes)
// ---------------------------------------------------------------------

/// Parsed --build list as a bitset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildTypes {
    pub any: bool,    // BUILD_ARCH_DEP
    pub all: bool,    // BUILD_ARCH_INDEP
    pub source: bool, // BUILD_SOURCE
}

impl BuildTypes {
    /// Default: BUILD_FULL.
    pub fn full() -> Self {
        BuildTypes {
            any: true,
            all: true,
            source: true,
        }
    }

    /// `set_build_type_from_options`: comma list of
    /// full|source|binary|any|all; unknown → usageerr text.
    pub fn from_options(list: &str) -> Result<Self, String> {
        let mut b = BuildTypes {
            any: false,
            all: false,
            source: false,
        };
        for t in list.split(',') {
            match t {
                "full" => {
                    b.any = true;
                    b.all = true;
                    b.source = true;
                }
                "source" => b.source = true,
                "binary" => {
                    b.any = true;
                    b.all = true;
                }
                "any" => b.any = true,
                "all" => b.all = true,
                other => return Err(format!("unknown build type {}", other)),
            }
        }
        Ok(b)
    }

    pub fn has_binary(&self) -> bool {
        self.any || self.all
    }
}

// ---------------------------------------------------------------------
// vendor taint + cross-executable (Dpkg::Vendor::Debian hooks)
// ---------------------------------------------------------------------

/// True if `dir` contains at least one regular file (recursive),
/// mirroring File::Find `-f`.
fn has_regular_file(dir: PathBuf) -> bool {
    let mut stack = vec![dir];
    while let Some(d) = stack.pop() {
        if let Ok(rd) = fs::read_dir(&d) {
            for e in rd.flatten() {
                let p = e.path();
                // perl -f follows symlinks
                if p.is_file() {
                    return true;
                }
                // File::Find does not descend into symlinked dirs
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    stack.push(p);
                }
            }
        }
    }
    false
}

/// `_build_tainted_by`: merged-usr alias check + /usr/local content.
fn debian_build_tainted_by() -> Vec<String> {
    let mut tainted = BTreeSet::new();
    'outer: for d in ["bin", "sbin", "lib", "lib32", "libo32", "libx32", "lib64"] {
        let p = Path::new("/").join(d);
        if let Ok(target) = fs::read_link(&p) {
            let t = target.to_string_lossy();
            if t == format!("usr/{}", d) || t == format!("/usr/{}", d) {
                tainted.insert("merged-usr-via-aliased-dirs".to_string());
                break 'outer;
            }
        }
    }
    let usr_local: &[(&str, &[&str])] = &[
        ("usr-local-has-configs", &["etc"]),
        ("usr-local-has-includes", &["include"]),
        ("usr-local-has-programs", &["bin", "sbin"]),
        ("usr-local-has-libraries", &["lib"]),
    ];
    for (tag, dirs) in usr_local {
        if dirs
            .iter()
            .any(|d| has_regular_file(Path::new("/usr/local").join(d)))
        {
            tainted.insert(tag.to_string());
        }
    }
    tainted.into_iter().collect()
}

/// `find_command($name)` — PATH lookup for an executable.
fn find_command(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// `is_cross_executable`: when cross-compiling, test whether a small
/// host-arch binary can be built and executed.
fn is_cross_executable(host_arch: &str, build_arch: &str) -> bool {
    if host_arch == build_arch {
        return false;
    }
    let Some(gnu) = arch::arch_to_gnutriplet(host_arch) else {
        return false;
    };
    let cc = format!("{}-gcc", gnu);
    if find_command(&cc).is_none() {
        return false;
    }
    let crossprog = "#include <unistd.h>\nint main() { write(1, \"ok\", 2); return 0; }\n";
    let tmp = std::env::temp_dir().join(format!(
        "dpkg-genbuildinfo-cross-{}-{}",
        std::process::id(),
        host_arch
    ));
    let compiled = std::process::Command::new(&cc)
        .args(["-w", "-x", "c", "-o"])
        .arg(&tmp)
        .arg("-")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .and_then(|mut c| {
            use std::io::Write;
            if let Some(mut i) = c.stdin.take() {
                let _ = i.write_all(crossprog.as_bytes());
            }
            c.wait()
        });
    match compiled {
        Ok(s) if s.success() => {
            let out = std::process::Command::new(&tmp)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .output();
            let _ = fs::remove_file(&tmp);
            matches!(out, Ok(o) if o.status.success() && o.stdout == b"ok")
        }
        _ => {
            let _ = fs::remove_file(&tmp);
            false
        }
    }
}

// ---------------------------------------------------------------------
// deb822 control renderer (Dpkg::Control::HashCore::output +
// CTRL_FILE_BUILDINFO field order)
// ---------------------------------------------------------------------

/// FIELD_ORDER{CTRL_FILE_BUILDINFO} — canonical output order.
const BUILDINFO_FIELD_ORDER: &[&str] = &[
    "Format",
    "Source",
    "Binary",
    "Architecture",
    "Version",
    "Binary-Only-Changes",
    "Checksums-Md5",
    "Checksums-Sha1",
    "Checksums-Sha256",
    "Build-Origin",
    "Build-Architecture",
    "Build-Kernel-Version",
    "Build-Date",
    "Build-Path",
    "Build-Tainted-By",
    "Installed-Build-Depends",
    "Environment",
];

/// Render ordered (name,value) fields per HashCore::output with
/// drop_empty semantics.
pub fn render_fields(fields: &[(String, String)]) -> String {
    // rank map
    let rank =
        |name: &str| -> Option<usize> { BUILDINFO_FIELD_ORDER.iter().position(|f| *f == name) };
    let mut keys: Vec<&String> = fields.iter().map(|(k, _)| k).collect();
    // dedupe keeping LAST value? perl hash: later assignment overwrites,
    // position stays at first insertion. Our fields vec may contain
    // unique names already; emulate: last value wins, first position.
    let mut order: Vec<String> = Vec::new();
    let mut vals: HashMap<String, String> = HashMap::new();
    for (k, v) in fields {
        if !vals.contains_key(k) {
            order.push(k.clone());
        }
        vals.insert(k.clone(), v.clone());
    }
    keys.clear();
    order.sort_by(|a, b| match (rank(a), rank(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.cmp(b),
    });
    let mut out = String::new();
    for k in order {
        let value = &vals[&k];
        // drop_empty: skip whitespace-only fields
        if !value.chars().any(|c| !c.is_whitespace()) {
            continue;
        }
        // split /\n/ — perl split drops TRAILING empty fields
        let mut parts: Vec<&str> = value.split('\n').collect();
        while parts.last() == Some(&"") {
            parts.pop();
        }
        let first = parts.first().copied().unwrap_or("");
        let mut kv = format!("{}:", k);
        if !first.is_empty() {
            kv.push(' ');
            kv.push_str(first);
        }
        kv.push('\n');
        for l in &parts[1..] {
            let l = l.trim_end();
            if l.is_empty() || l.chars().all(|c| c == '.') {
                kv.push_str(" .");
                kv.push_str(l);
                kv.push('\n');
            } else {
                kv.push(' ');
                kv.push_str(l);
                kv.push('\n');
            }
        }
        out.push_str(&kv);
    }
    out
}

// ---------------------------------------------------------------------
// generate()
// ---------------------------------------------------------------------

pub struct BuildInfo {
    pub text: String,
    pub filename: String,
    /// The Architecture field value (for the files-list update match).
    pub arch_field: String,
    /// Source stanza Section/Priority for the files-list entry.
    pub section: String,
    pub priority: String,
    /// spackage used for the files-list update match.
    pub spackage: String,
}

pub struct GenOpts {
    pub always_kernel: bool,
    pub always_path: bool,
}

/// Full `dpkg-genbuildinfo` generation after arg parsing.
/// `latest`/`prev` are the changelog_parse results (latest entry and
/// the entry at offset 1 for Binary-Only source versions).
/// `fileslistfile` is loaded lazily inside, at the same point the
/// reference calls `$dist->load` (after the .dsc checksum, before the
/// binary-artifact checksums).
/// perl `"$dir/$file"` — empty $dir still yields a leading '/'.
fn upload_join(dir: &Path, file: &str) -> PathBuf {
    if dir.as_os_str().is_empty() {
        PathBuf::from(format!("/{file}"))
    } else {
        dir.join(file)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn generate(
    prog: &str,
    control_text: &str,
    latest: &sigmaos_dpkg_parsechangelog::ChangelogEntry,
    prev: Option<&sigmaos_dpkg_parsechangelog::ChangelogEntry>,
    fileslistfile: &str,
    upload_dir: &Path,
    build: BuildTypes,
    admindir: &Path,
    opts: &GenOpts,
) -> Result<BuildInfo, String> {
    let cf = parse_control_fields(control_text);

    // changelog-derived values (Dpkg::Control field semantics)
    let spackage = if latest.package.is_empty() {
        "unknown".to_string()
    } else {
        latest.package.clone()
    };
    let binaryversion = if latest.version.is_empty() {
        "unknown".to_string()
    } else {
        latest.version.clone()
    };
    let binary_only = latest
        .header_fields
        .iter()
        .find(|(k, _)| k == "Binary-Only")
        .map(|(_, v)| !v.is_empty() && v != "0")
        .unwrap_or(false);
    // Dpkg::Version->new(undef) when Binary-Only has no previous
    // entry: perl warns three times, then stringifies to ''.
    if binary_only && prev.is_none() {
        eprintln!("Use of uninitialized value $ver in pattern match (m//) at /usr/share/perl5/Dpkg/Version.pm line 105.");
        eprintln!("Use of uninitialized value $ver in pattern match (m//) at /usr/share/perl5/Dpkg/Version.pm line 112.");
        eprintln!("Use of uninitialized value in concatenation (.) or string at /usr/share/perl5/Dpkg/Version.pm line 236.");
    }
    let sourceversion = if binary_only {
        prev.map(|p| {
            if p.version.is_empty() {
                "unknown".to_string()
            } else {
                p.version.clone()
            }
        })
        .unwrap_or_default()
    } else {
        binaryversion.clone()
    };
    let sversion = omit_epoch(&sourceversion);

    let mut sums = Checksums::default();
    let mut archvalues: Vec<String> = Vec::new();
    let mut archadded: HashSet<String> = HashSet::new();
    let mut binaries: BTreeSet<String> = BTreeSet::new();

    // .dsc for source builds (not via files list)
    if build.source {
        let dsc = format!("{}_{}.dsc", spackage, sversion);
        let p = upload_join(upload_dir, &dsc);
        sums.add_from_path(&p, &dsc)?;
        archvalues.push("source".to_string());
    }

    // `$dist->load($fileslistfile) if -e $fileslistfile` — after the
    // .dsc checksum, before the binary-artifact checksums, and
    // regardless of the selected build types.
    let mut files = FilesList::default();
    if Path::new(fileslistfile).exists() {
        {
            let l = load_files(fileslistfile)?;
            for w in &l.warnings {
                warn(prog, w);
            }
            files = l;
        }
    }
    let dist_count = files.count;

    if build.has_binary() {
        if dist_count == 0 {
            return Err(
                "binary build with no binary artifacts found; .buildinfo is meaningless".into(),
            );
        }
        for f in sorted_files(&files) {
            if f.filename.ends_with(".buildinfo") {
                continue;
            }
            if let Some(arch_) = &f.arch {
                let arch_all = arch_ == "all";
                if !build.all && arch_all {
                    continue;
                }
                if !build.any && !arch_all {
                    continue;
                }
                if let Some(pkg) = &f.package {
                    binaries.insert(pkg.clone());
                }
            }
            let p = upload_join(upload_dir, &f.filename);
            sums.add_from_path(&p, &f.filename)?;
            if let Some(pt) = &f.package_type {
                if (pt == "deb" || pt == "udeb") && f.arch.is_some() {
                    let a = f.arch.clone().unwrap();
                    if archadded.insert(a.clone()) {
                        archvalues.push(a);
                    }
                }
            }
        }
    }

    // ---- fields (perl assignment order; render re-sorts anyway) ----
    let mut fields: Vec<(String, String)> = Vec::new();
    fields.push(("Format".into(), "1.0".into()));
    fields.push(("Source".into(), spackage.clone()));
    if !binaries.is_empty() {
        let mut bin = binaries.iter().cloned().collect::<Vec<_>>().join(" ");
        // $fields->{'Binary'} =~ s/(.{0,980}) /$1\n/g when > 980
        if bin.len() > 980 {
            bin = wrap_at_980(&bin);
        }
        fields.push(("Binary".into(), bin));
    }
    if !archvalues.is_empty() {
        let mut av = archvalues.clone();
        av.sort();
        fields.push(("Architecture".into(), av.join(" ")));
    }
    fields.push(("Version".into(), binaryversion.clone()));

    if binary_only {
        let maintainer = latest.maintainer.clone().unwrap_or_default();
        let date = latest.date.clone().unwrap_or_default();
        let changes = latest.dpkg_changes();
        fields.push(("Source".into(), format!("{} ({})", spackage, sourceversion)));
        // c_set overwrites Source in place — our render dedupes last-wins
        // at first position, matching perl hash semantics.
        fields.push((
            "Binary-Only-Changes".into(),
            format!("{}\n\n -- {}  {}", changes, maintainer, date),
        ));
    }

    if let Some(origin) = build_origin() {
        fields.push(("Build-Origin".into(), origin));
    }
    fields.push(("Build-Architecture".into(), arch::get_build_arch()));
    fields.push(("Build-Date".into(), build_date()));

    if opts.always_kernel {
        if let Ok(u) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
            let _ = u;
        }
        // uname -r / uname -v equivalent via /proc or uname cmd
        let (rel, ver) = kernel_release_version();
        fields.push(("Build-Kernel-Version".into(), format!("{} {}", rel, ver)));
    }

    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    // --always-include-path forces it; otherwise the first
    // builtin-system-build-paths prefix matching cwd wins.
    let mut build_path: Option<String> = None;
    if opts.always_path {
        build_path = Some(cwd.clone());
    } else {
        for root in system_build_paths() {
            if cwd.starts_with(&root) {
                build_path = Some(cwd.clone());
                break;
            }
        }
    }
    if let Some(bp) = build_path {
        fields.push(("Build-Path".into(), bp));
    }

    // run_vendor_hook('build-tainted-by'): Debian-family vendors run
    // _build_tainted_by (sorted keys); Default returns empty.
    let mut tainted: Vec<String> = match vendor_family() {
        VendorFamily::Debian => debian_build_tainted_by(),
        VendorFamily::Default => Vec::new(),
    };
    let host_arch = arch::get_host_arch();
    let build_arch = arch::get_build_arch();
    if is_cross_executable(&host_arch, &build_arch) {
        // pushed AFTER the sorted vendor-hook list, not re-sorted
        tainted.push("can-execute-cross-built-programs".to_string());
    }
    if !tainted.is_empty() {
        fields.push((
            "Build-Tainted-By".into(),
            format!("\n{}", tainted.join("\n")),
        ));
    }

    // checksums export (FIELD_ORDER places them before Build-Origin)
    fields.push(("Checksums-Md5".into(), sums.export(0)));
    fields.push(("Checksums-Sha1".into(), sums.export(1)));
    fields.push(("Checksums-Sha256".into(), sums.export(2)));

    // Installed-Build-Depends: "\n" . join(", ", deps) then
    // s/, /,\n/g  →  "\ndep1,\ndep2"
    let deps = installed_build_depends(prog, &cf, build, admindir);
    if !deps.is_empty() {
        let texts: Vec<&str> = deps.iter().map(|d| d.text.as_str()).collect();
        fields.push((
            "Installed-Build-Depends".into(),
            format!("\n{}", texts.join(",\n")),
        ));
    }

    // Environment
    let env: Vec<String> = ENV_ALLOWED
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .map(|(k, v)| format!("{}=\"{}\"", k, v.replace('"', "\\\"")))
        .collect();
    if !env.is_empty() {
        let mut env_sorted = env;
        env_sorted.sort();
        fields.push(("Environment".into(), format!("\n{}", env_sorted.join("\n"))));
    }

    // filename: <src>_<bversion-noepoch>_<arch>.buildinfo
    let bversion = omit_epoch(&binaryversion);
    let arch_suffix = if build.any {
        arch::get_host_arch()
    } else if build.all {
        "all".to_string()
    } else {
        "source".to_string()
    };
    let filename = format!("{}_{}_{}.buildinfo", spackage, bversion, arch_suffix);
    let arch_field = fields
        .iter()
        .find(|(k, _)| k == "Architecture")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let section = field(&cf, "Section").unwrap_or("-").to_string();
    let priority = field(&cf, "Priority").unwrap_or("-").to_string();
    Ok(BuildInfo {
        text: render_fields(&fields),
        filename,
        arch_field,
        section,
        priority,
        spackage,
    })
}

/// perl `s/(.{0,980}) /$1\n/g` on the Binary field.
fn wrap_at_980(s: &str) -> String {
    let mut out = s.to_string();
    loop {
        if out.len() <= 980 {
            break;
        }
        // find last ' ' at char-index <= 980
        let b = out.as_bytes();
        let mut pos = None;
        let mut i = 0;
        while i < b.len() && i <= 980 {
            if b[i] == b' ' {
                pos = Some(i);
            }
            i += 1;
        }
        match pos {
            Some(p) => {
                out.replace_range(p..=p, "\n");
            }
            None => break,
        }
    }
    out
}

fn kernel_release_version() -> (String, String) {
    // uname -r and uname -v
    let r = std::process::Command::new("uname")
        .arg("-r")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let v = std::process::Command::new("uname")
        .arg("-v")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    (r, v)
}

// ---------------------------------------------------------------------
// files-list update for non-stdout output
// ---------------------------------------------------------------------

/// The non-stdout tail of dpkg-genbuildinfo: lock
/// `debian/control` (or the -c controlfile), reload
/// the files list, drop stale .buildinfo entries for this package,
/// append the new one, save `<files>.new` → rename; then write the
/// buildinfo `<out>.new` → rename.
pub fn update_files_and_write(
    prog: &str,
    files_path: &Path,
    controlfile: &str,
    bi: &BuildInfo,
    out_path: &Path,
    entry_filename: &str,
) -> Result<(), String> {
    // Lock `debian/control` (or the -c controlfile when that is
    // absent) for the duration of the debian/files update, like the
    // reference's sysopen+file_lock on $lockfile.
    let lockfile = if Path::new("debian/control").exists() {
        "debian/control".to_string()
    } else {
        controlfile.to_string()
    };
    let lockfh = match fs::OpenOptions::new().write(true).open(&lockfile) {
        Ok(f) => f,
        Err(e) => {
            return Err(format!("cannot write {}: {}", lockfile, io_err_str(&e)));
        }
    };
    if let Err(e) = lockfh.lock() {
        return Err(format!("cannot lock {}: {}", lockfile, io_err_str(&e)));
    }

    // reload files list (warnings already printed by caller's load;
    // perl loads again here — duplicate warnings re-emit)
    let mut list = FilesList::default();
    if files_path.exists() {
        {
            let l = load_files(files_path.to_string_lossy().as_ref())?;
            for w in &l.warnings {
                warn(prog, w);
            }
            list = l;
        }
    }
    // remove stale buildinfo entries for this package/arch
    let arch_field = &bi.arch_field;
    list.files.retain(|f| {
        !(f.package.as_deref() == Some(bi.spackage.as_str())
            && f.package_type.as_deref() == Some("buildinfo")
            && (f.arch.as_deref() == Some(arch_field.as_str())
                || f.arch.as_deref() == Some("all")
                || f.arch.as_deref() == Some("source")))
    });
    // rebuild by_name for the retained set
    list.by_name.clear();
    for (i, f) in list.files.iter().enumerate() {
        list.by_name.insert(f.filename.clone(), i);
    }
    // add_file($buildinfo, section, priority) — $buildinfo is
    // basename($outputfile) for -O<file>, else the generated name.
    if let Some(mut f) = parse_filename(entry_filename) {
        f.section = bi.section.clone();
        f.priority = bi.priority.clone();
        if let Some(&idx) = list.by_name.get(&f.filename) {
            list.files[idx] = f;
        } else {
            list.by_name.insert(f.filename.clone(), list.files.len());
            list.files.push(f);
        }
    } else {
        return Err(format!("invalid filename {}", entry_filename));
    }
    // save: sorted "name section priority attrs" to <files>.new → rename
    let mut entries: Vec<&DistFile> = list.files.iter().collect();
    entries.sort_by(|a, b| a.filename.cmp(&b.filename));
    let mut text = String::new();
    for f in entries {
        let mut line = format!("{} {} {}", f.filename, f.section, f.priority);
        for (k, v) in &f.attrs {
            if v.is_none() {
                eprintln!("Use of uninitialized value in concatenation (.) or string at /usr/share/perl5/Dpkg/Dist/Files.pm line 198.");
            }
            line.push_str(&format!(" {}={}", k, v.as_deref().unwrap_or("")));
        }
        line.push('\n');
        text.push_str(&line);
    }
    let target_new = PathBuf::from(format!("{}.new", files_path.display()));
    fs::write(&target_new, &text)
        .map_err(|e| format!("cannot write {}: {}", target_new.display(), io_err_str(&e)))?;
    fs::rename(&target_new, files_path)
        .map_err(|e| format!("install new files list file: {}", io_err_str(&e)))?;

    // release the lock before writing the buildinfo itself
    drop(lockfh);

    // write buildinfo .new → rename
    let out_new = PathBuf::from(format!("{}.new", out_path.display()));
    fs::write(&out_new, &bi.text)
        .map_err(|e| format!("cannot write {}: {}", out_new.display(), io_err_str(&e)))?;
    fs::rename(&out_new, out_path).map_err(|e| {
        format!(
            "cannot install output buildinfo file '{}': {}",
            out_path.display(),
            io_err_str(&e)
        )
    })?;
    Ok(())
}

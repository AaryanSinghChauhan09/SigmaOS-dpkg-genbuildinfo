#![forbid(unsafe_code)]
//! dpkg-genbuildinfo — generate Debian `.buildinfo` files.
//!
//! Replicates the observable behavior of dpkg's perl
//! `dpkg-genbuildinfo` (dpkg 1.22.x): reads `debian/control` +
//! `debian/changelog` + the upload files list (`debian/files` or `-f`),
//! checksums artifacts from the upload directory, resolves installed
//! build dependencies via `dpkg-query`, and emits the deb822 field
//! order used by real .buildinfo files.

use md5::{Digest, Md5};
use sha1::Sha1;
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

// ---------- debian/files parsing (Dpkg::Dist::Files semantics) ----------

/// One entry of a `debian/files`-style list.
#[derive(Debug, Clone)]
pub struct DistFile {
    pub filename: String,
    pub section: String,
    pub priority: String,
    pub attrs: BTreeMap<String, String>,
    // parsed from the common <name>_<version>_<arch>.<type> pattern
    pub package: Option<String>,
    pub version: Option<String>,
    pub arch: Option<String>,
    pub package_type: Option<String>,
}

/// filename pattern 1 (Dpkg::Dist::Files::parse_filename):
/// `^([-+:.0-9a-z]+)_([^_]+)_([-\\w]+)\\.([a-z0-9.]+)$`
/// NAME (no `_`), VERSION (no `_`), ARCH (no `.`), EXT (lowercase+digits+dots).
fn parse_common_filename(fn_: &str) -> Option<DistFile> {
    let (name, rest) = fn_.split_once('_')?;
    let (version, tail) = rest.split_once('_')?;
    let (arch, ext) = tail.split_once('.')?;
    let name_ok = !name.is_empty()
        && name
            .bytes()
            .all(|b| matches!(b, b'-' | b'+' | b':' | b'.' | b'0'..=b'9' | b'a'..=b'z'));
    let ver_ok = !version.is_empty(); // [^_]+ guaranteed by split_once
    let arch_ok = !arch.is_empty()
        && arch
            .bytes()
            .all(|b| b == b'-' || b == b'_' || b.is_ascii_alphanumeric());
    let ext_ok = !ext.is_empty()
        && ext
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.');
    if !(name_ok && ver_ok && arch_ok && ext_ok) {
        return None;
    }
    Some(DistFile {
        filename: fn_.to_string(),
        section: String::new(),
        priority: String::new(),
        attrs: BTreeMap::new(),
        package: Some(name.to_string()),
        version: Some(version.to_string()),
        arch: Some(arch.to_string()),
        package_type: Some(ext.to_string()),
    })
}

/// filename pattern 2: bare `[-+:.,_0-9a-zA-Z~]+`
fn parse_plain_filename(fn_: &str) -> Option<DistFile> {
    if !fn_.is_empty()
        && fn_.bytes().all(|b| matches!(b, b'-' | b'+' | b':' | b'.' | b',' | b'_' | b'=' | b'~' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z'))
    {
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

/// Parse a `debian/files` list. Line format:
/// `filename section priority [key=value ...]`
pub fn parse_files_list(text: &str) -> Result<Vec<DistFile>, String> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        // filename section priority (attrs)*
        let mut it = line.split_whitespace();
        let (fname, section, priority) = match (it.next(), it.next(), it.next()) {
            (Some(a), Some(b), Some(c)) => (a, b, c),
            _ => {
                return Err(format!(
                    "badly formed line in files list file, line {}",
                    i + 1
                ))
            }
        };
        let mut f = parse_filename(fname)
            .ok_or_else(|| format!("badly formed file name in files list file, line {}", i + 1))?;
        f.section = section.to_string();
        f.priority = priority.to_string();
        for attr in it {
            let (k, v) = attr
                .split_once('=')
                .ok_or_else(|| format!("badly formed line in files list file, line {}", i + 1))?;
            f.attrs.insert(k.to_string(), v.to_string());
        }
        out.push(f);
    }
    Ok(out)
}

// ---------- control / changelog ----------

/// First-stanza deb822 fields of a control file.
pub fn parse_control_fields(text: &str) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut last: Option<usize> = None;
    for line in text.lines() {
        if line.trim().is_empty() {
            break; // end of first stanza
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            if let (Some(i), Some(rest)) = (last, line.trim().strip_prefix(' ')) {
                let _ = i;
                fields[last.unwrap()].1.push(' ');
                fields[last.unwrap()].1.push_str(rest.trim_end());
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

/// First changelog entry header: `name (version) dist; urgency=...`
/// Returns (name, version).
pub fn parse_changelog_header(text: &str) -> Option<(String, String)> {
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        // name (version) ...
        if let Some(open) = l.find('(') {
            if let Some(close) = l[open..].find(')') {
                let name = l[..open].trim().to_string();
                let version = l[open + 1..open + close].trim().to_string();
                if !name.is_empty() && !version.is_empty() {
                    return Some((name, version));
                }
            }
        }
        return None;
    }
    None
}

// ---------- checksums ----------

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

/// Checksum one file under all three algorithms.
pub fn checksum_file(path: &Path) -> io::Result<ChecksumEntry> {
    let data = fs::read(path)?;
    let (md5, sha1, sha256) = hash3(&data);
    Ok(ChecksumEntry {
        name: path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "-".into()),
        size: data.len() as u64,
        md5,
        sha1,
        sha256,
    })
}

// ---------- environment / vendor / date ----------

/// Whitelist of environment variables recorded in .buildinfo
/// (mirrors Dpkg::BuildInfo @env_allowed).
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

/// Build-Origin: Vendor field of the dpkg origins file for $DEB_VENDOR
/// (default `default`), mirroring Dpkg::Vendor::get_current_vendor.
pub fn build_origin(origins_dir: &Path) -> Option<String> {
    let vendor = std::env::var("DEB_VENDOR").unwrap_or_else(|_| "default".into());
    let file = origins_dir.join(&vendor);
    let text = fs::read_to_string(file).ok()?;
    parse_control_fields(&text)
        .into_iter()
        .find(|(k, _)| k == "Vendor")
        .map(|(_, v)| v)
}

/// RFC 2822 build date in local time (`LC_ALL=C date -R` equivalent).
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
    // Fallback: UTC RFC 2822 from system time.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{} (UTC)", rfc2822_from_unix(secs as i64))
}

fn rfc2822_from_unix(t: i64) -> String {
    // days-from-civil inverse (Howard Hinnant's algorithm)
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
    // 1970-01-01 was Thursday; days since epoch mod 7
    let wd = WD[days.rem_euclid(7) as usize];
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} +0000",
        wd,
        d,
        MO[(m - 1) as usize],
        year,
        hh,
        mm,
        ss
    )
}

/// Debian build architecture (native).
pub fn build_arch() -> String {
    for cmd in [
        ("dpkg-architecture", vec!["-qDEB_BUILD_ARCH"]),
        ("dpkg", vec!["--print-architecture"]),
    ] {
        if let Ok(o) = std::process::Command::new(cmd.0).args(&cmd.1).output() {
            let a = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if o.status.success() && !a.is_empty() {
                return a;
            }
        }
    }
    match std::env::consts::ARCH {
        "x86_64" => "amd64".into(),
        "aarch64" => "arm64".into(),
        "i686" => "i386".into(),
        other => other.to_string(),
    }
}

// ---------- installed build deps ----------

/// Extract package names from a Build-Depends-style field value.
/// Like dpkg-genbuildinfo's append_deps, EVERY alternative of an
/// OR-dependency is returned — the resolver cannot know which one was
/// effectively used, so all are recorded. Arch (`:amd64`), version
/// (`(>= 1)`), arch-restriction (`[amd64]`) and profile (`<!nocheck>`)
/// qualifiers are stripped (foreign-arch matching is a documented
/// limitation).
pub fn dep_names(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    for entry in value.split(',') {
        for alt in entry.split('|') {
            let name: String = alt
                .trim()
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(*c, '(' | '[' | '<' | ':'))
                .collect();
            if !name.is_empty() {
                out.push(name.to_string());
            }
        }
    }
    out
}

/// An installed package as seen by the dependency closure walk.
#[derive(Debug, Clone)]
pub struct InstalledPkg {
    pub version: String,
    /// Raw Depends/Pre-Depends field values (each may hold a list).
    pub deps: Vec<String>,
    /// Virtual package names this package Provides (version stripped).
    pub provides: Vec<String>,
    /// `Essential: yes` in the status file — seeded into the closure
    /// like dpkg-genbuildinfo's parse_status does.
    pub essential: bool,
}

/// Installed package database: name -> package info.
pub type InstalledDb = BTreeMap<String, InstalledPkg>;

/// `name (= version)` for the transitive closure of the selected
/// Build-Depends* fields, sorted — mirrors
/// dpkg-genbuildinfo's collect_installed_builddeps: it seeds the walk
/// with `Essential: yes` packages and `build-essential` (the Debian
/// vendor hook's builtin-build-depends), then follows Depends and
/// Pre-Depends recursively, expanding every OR alternative and every
/// Provides implementation of virtual packages. Foreign-arch
/// (`:arch`) deps are treated as native (documented limitation).
pub fn installed_build_depends(
    fields: &[(String, String)],
    dep_fields: &[&str],
    db: &InstalledDb,
) -> Vec<String> {
    let mut queue: Vec<String> = Vec::new();
    queue.extend(
        db.iter()
            .filter(|(_, p)| p.essential)
            .map(|(n, _)| n.clone()),
    );
    queue.push("build-essential".to_string());
    for (k, v) in fields {
        if dep_fields.contains(&k.as_str()) {
            queue.extend(dep_names(v));
        }
    }
    let mut seen = BTreeSet::new();
    let mut out = BTreeSet::new();
    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        if let Some(pkg) = db.get(&name) {
            out.insert(format!("{} (= {})", name, pkg.version));
            for d in &pkg.deps {
                queue.extend(dep_names(d));
            }
            continue;
        }
        // Virtual package: enqueue every installed provider, like the
        // real tool ("we cannot know which implementation was used").
        for (prov, _) in db
            .iter()
            .filter(|(_, p)| p.provides.iter().any(|pr| pr == &name))
        {
            queue.push(prov.clone());
        }
    }
    out.into_iter().collect()
}

// ---------- build types ----------

/// Parsed --build list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildTypes {
    pub any: bool,    // arch-dependent binary artifacts + Build-Depends-Arch
    pub all: bool,    // arch-independent binary artifacts + Build-Depends-Indep
    pub source: bool, // source artifacts (.dsc) + 'source' arch value
}

impl BuildTypes {
    pub fn parse(list: &str) -> Result<Self, String> {
        let mut b = BuildTypes {
            any: false,
            all: false,
            source: false,
        };
        for t in list.split(',') {
            match t.trim() {
                "any" => b.any = true,
                "all" => b.all = true,
                "source" => b.source = true,
                "binary" => {
                    b.any = true;
                    b.all = true;
                }
                "full" => {
                    b.any = true;
                    b.all = true;
                    b.source = true;
                }
                other => return Err(format!("unknown build type '{}'", other)),
            }
        }
        Ok(b)
    }

    pub fn has_binary(&self) -> bool {
        self.any || self.all
    }
}

/// True if `dir` contains at least one regular file (recursive),
/// mirroring the vendor hook's File::Find `-f` check.
fn has_regular_file(dir: PathBuf) -> bool {
    let mut stack = vec![dir];
    while let Some(d) = stack.pop() {
        if let Ok(rd) = fs::read_dir(&d) {
            for e in rd.flatten() {
                let p = e.path();
                if let Ok(ft) = e.file_type() {
                    if ft.is_file() {
                        return true;
                    }
                    if ft.is_dir() {
                        stack.push(p);
                    }
                }
            }
        }
    }
    false
}

// ---------- .buildinfo generation ----------

pub struct BuildInfo {
    pub text: String,
    pub filename: String,
}

/// Generate a .buildinfo.
///
/// * `control_text` — contents of the main control file
/// * `changelog_text` — contents of the changelog (version source)
/// * `files` — parsed debian/files entries
/// * `upload_dir` — directory containing the artifacts
/// * `build` — selected build types
/// * `db` — installed package name -> version map
pub fn generate(
    control_text: &str,
    changelog_text: &str,
    files: &[DistFile],
    upload_dir: &Path,
    build: BuildTypes,
    db: &InstalledDb,
) -> Result<BuildInfo, String> {
    let cf = parse_control_fields(control_text);
    let source = field(&cf, "Source")
        .ok_or("no Source field in control file")?
        .to_string();
    let (cl_name, version) = parse_changelog_header(changelog_text)
        .ok_or("cannot parse changelog: no version entry found")?;
    let _ = cl_name;

    // version without epoch for the .dsc artifact name
    let sversion = version.split(':').nth(1).unwrap_or(&version).to_string();

    let mut sums: BTreeMap<String, ChecksumEntry> = BTreeMap::new();
    let mut archvalues: BTreeSet<String> = BTreeSet::new();
    let mut binaries: BTreeSet<String> = BTreeSet::new();

    // .dsc is added directly for source builds (not via files list).
    if build.source {
        let dsc_name = format!("{}_{}.dsc", source, sversion);
        let p = upload_dir.join(&dsc_name);
        let data = fs::read(&p).map_err(|e| format!("cannot checksum {}: {}", dsc_name, e))?;
        let (md5, sha1, sha256) = hash3(&data);
        sums.insert(
            dsc_name.clone(),
            ChecksumEntry {
                name: dsc_name,
                size: data.len() as u64,
                md5,
                sha1,
                sha256,
            },
        );
        archvalues.insert("source".into());
    }

    if build.has_binary() {
        if files.is_empty() {
            return Err(
                "binary build with no binary artifacts found; .buildinfo is meaningless".into(),
            );
        }
        for f in files {
            if f.filename.ends_with(".buildinfo") {
                continue;
            }
            if let Some(arch) = &f.arch {
                let arch_all = arch == "all";
                if !build.all && arch_all {
                    continue;
                }
                if !build.any && !arch_all {
                    continue;
                }
            }
            if matches!(f.package_type.as_deref(), Some("deb") | Some("udeb")) {
                if let Some(pkg) = &f.package {
                    binaries.insert(pkg.clone());
                }
                if let Some(arch) = &f.arch {
                    archvalues.insert(arch.clone());
                }
            }
            let p = upload_dir.join(&f.filename);
            let e =
                checksum_file(&p).map_err(|e| format!("cannot checksum {}: {}", f.filename, e))?;
            sums.insert(e.name.clone(), e);
        }
    }

    // ---- render ----
    let mut out = String::new();
    out.push_str("Format: 1.0\n");
    out.push_str(&format!("Source: {}\n", source));
    if !binaries.is_empty() {
        out.push_str(&format!(
            "Binary: {}\n",
            binaries.iter().cloned().collect::<Vec<_>>().join(" ")
        ));
    }
    if !archvalues.is_empty() {
        // Real .buildinfo lists binary arches first, 'source' last.
        let mut archs: Vec<&String> = archvalues.iter().collect();
        archs.sort_by_key(|a| if a.as_str() == "source" { 1 } else { 0 });
        out.push_str(&format!(
            "Architecture: {}\n",
            archs
                .iter()
                .map(|a| a.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    out.push_str(&format!("Version: {}\n", version));

    // Checksums-* come right after Version in real .buildinfo files.
    for (label, alg) in [
        ("Checksums-Md5", 0u8),
        ("Checksums-Sha1", 1u8),
        ("Checksums-Sha256", 2u8),
    ] {
        out.push_str(&format!("{}:\n", label));
        for e in sums.values() {
            let sum = match alg {
                0 => &e.md5,
                1 => &e.sha1,
                _ => &e.sha256,
            };
            out.push_str(&format!(" {} {} {}\n", sum, e.size, e.name));
        }
    }

    if let Some(origin) = build_origin(Path::new("/etc/dpkg/origins")) {
        out.push_str(&format!("Build-Origin: {}\n", origin));
    }
    out.push_str(&format!("Build-Architecture: {}\n", build_arch()));
    out.push_str(&format!("Build-Date: {}\n", build_date()));

    // Build-Tainted-By — Debian vendor hook semantics:
    // merged-usr: /bin|/sbin|/lib* symlink -> usr<path>;
    // usr-local-*: any regular file under the mapped /usr/local dirs.
    let mut tainted = Vec::new();
    'outer: for d in ["bin", "sbin", "lib", "lib32", "libo32", "libx32", "lib64"] {
        let p = Path::new("/").join(d);
        if let Ok(target) = fs::read_link(&p) {
            let t = target.to_string_lossy();
            if t == format!("usr/{}", d) || t == format!("/usr/{}", d) {
                tainted.push("merged-usr-via-aliased-dirs".to_string());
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
            tainted.push(tag.to_string());
        }
    }
    if !tainted.is_empty() {
        tainted.sort();
        tainted.dedup();
        out.push_str("Build-Tainted-By:\n");
        for t in &tainted {
            out.push_str(&format!(" {}\n", t));
        }
    }

    // Dep-field selection per build type: source→Build-Depends,
    // any→+Build-Depends-Arch, all→+Build-Depends-Indep.
    let mut dep_fields: Vec<&str> = vec!["Build-Depends"];
    if build.any {
        dep_fields.push("Build-Depends-Arch");
    }
    if build.all {
        dep_fields.push("Build-Depends-Indep");
    }
    let deps = installed_build_depends(&cf, &dep_fields, db);
    if !deps.is_empty() {
        out.push_str("Installed-Build-Depends:\n");
        for (i, d) in deps.iter().enumerate() {
            let comma = if i + 1 < deps.len() { "," } else { "" };
            out.push_str(&format!(" {}{}\n", d, comma));
        }
    }

    // Environment (whitelisted vars present in environ)
    let env: Vec<String> = ENV_ALLOWED
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .map(|(k, v)| format!("{}=\"{}\"", k, v.replace('"', "\\\"")))
        .collect();
    if !env.is_empty() {
        let mut env_sorted = env;
        env_sorted.sort();
        out.push_str("Environment:\n");
        for e in env_sorted {
            out.push_str(&format!(" {}\n", e));
        }
    }

    // Filename: <src>_<ver>_<arch|source>.buildinfo — arch is the
    // build architecture for binary builds, 'source' when source-only.
    let suffix = if build.has_binary() && !build.source {
        build_arch()
    } else {
        "source".to_string()
    };
    let filename = format!("{}_{}_{}.buildinfo", source, version, suffix);
    Ok(BuildInfo {
        text: out,
        filename,
    })
}

use sigmaos_dpkg_genbuildinfo::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

// ------------------------------------------------------------------
// Unit: files-list parsing (Dpkg::Dist::Files::load)
// ------------------------------------------------------------------

#[test]
fn files_list_parses_common_and_plain_names() {
    let text = "probe_2.0-1.dsc source optional\n\
                probe_2.0-1_amd64.deb utils optional arch=amd64\n\
                rawfile.tar.gz utils optional\n";
    let files = load_files_text(text).unwrap();
    assert_eq!(files.files.len(), 3);
    assert_eq!(files.files[0].filename, "probe_2.0-1.dsc");
    // .dsc has a single underscore -> bare filename, no package/arch
    assert_eq!(files.files[0].package, None);
    assert_eq!(files.files[0].arch, None);
    assert_eq!(files.files[1].arch.as_deref(), Some("amd64"));
    assert_eq!(
        files.files[1].attrs.get("arch").and_then(|v| v.as_deref()),
        Some("amd64")
    );
    assert_eq!(files.files[2].package, None);
}

#[test]
fn files_list_rejects_malformed_lines() {
    assert!(load_files_text("only two\n").is_err());
    assert!(load_files_text("a b c bad attr!\n").is_err());
}

// ------------------------------------------------------------------
// Unit: control field parsing + misc helpers
// ------------------------------------------------------------------

#[test]
fn control_fields_parse_source_stanza() {
    // first paragraph (Source stanza) fields only
    let ctl = "Source: probe\nVersion: 9.9\nDescription: x\n y\n\nPackage: probe\n";
    let f = parse_control_fields(ctl);
    assert_eq!(f[0].0, "Source");
    assert_eq!(f[0].1, "probe");
    assert!(f.iter().any(|(k, _)| k == "Description"));
}

#[test]
fn omit_epoch_strips_debian_revision_epoch() {
    assert_eq!(omit_epoch("1:2.0-1"), "2.0-1");
    assert_eq!(omit_epoch("2.0-1"), "2.0-1");
}

#[test]
fn dep_simple_parses_name_archqual_and_restrictions() {
    let d = parse_dep_simple("libfoo-dev:any", true).unwrap();
    assert_eq!(d.package, "libfoo-dev");
    assert_eq!(d.archqual.as_deref(), Some("any"));
    assert!(parse_dep_simple("not a dep", true).is_none());
    // :native only allowed for build deps
    assert!(parse_dep_simple("gcc:native", false).is_none());
    assert!(parse_dep_simple("gcc:native", true).is_some());
}

#[test]
fn build_types_parse_and_combine() {
    let b = BuildTypes::from_options("binary,any").unwrap();
    assert!(b.has_binary());
    assert!(b.any);
    assert!(BuildTypes::from_options("bogus").is_err());
}

// ------------------------------------------------------------------
// E2E: differential vs the reference dpkg-genbuildinfo
// ------------------------------------------------------------------

const CHANGELOG: &str = "probe (2.0-1) unstable; urgency=medium\n\n  * thing\n\n -- A U Thor <a@b.c>  Mon, 01 Jan 2024 00:00:00 +0000\n\nprobe (1.0-1) unstable; urgency=low\n\n  * init\n\n -- A U Thor <a@b.c>  Sun, 01 Jan 2023 00:00:00 +0000\n";

const CONTROL: &str = "Source: probe\nSection: utils\nPriority: optional\nMaintainer: A U Thor <a@b.c>\nBuild-Depends: debhelper-compat (= 13)\nStandards-Version: 4.6.2\n\nPackage: probe\nArchitecture: amd64\nDepends: libc6 (>= 2.34)\nDescription: test package\n probe desc\n";

const FILES: &str = "probe_2.0-1.dsc source optional\nprobe_2.0-1_amd64.deb utils optional arch=amd64\nprobe_2.0-1_all.deb utils optional arch=all\n";

fn fixture(dir: &Path) {
    fs::create_dir_all(dir.join("upload")).unwrap();
    fs::write(dir.join("debian.changelog"), CHANGELOG).unwrap();
    fs::write(dir.join("control"), CONTROL).unwrap();
    fs::write(dir.join("files"), FILES).unwrap();
    for f in [
        "probe_2.0-1.dsc",
        "probe_2.0-1_amd64.deb",
        "probe_2.0-1_all.deb",
    ] {
        fs::write(dir.join("upload").join(f), b"").unwrap();
    }
}

/// Normalize fields that legitimately differ between runs/hosts.
fn normalize(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        if line.starts_with("Build-Date:") {
            out.push_str("Build-Date: X\n");
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn snapshot(dir: &Path) -> Vec<(String, String)> {
    let mut v = Vec::new();
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            v.extend(snapshot(&p));
        } else {
            v.push((
                p.strip_prefix(dir).unwrap().to_string_lossy().into_owned(),
                normalize(&fs::read_to_string(&p).unwrap_or_default()),
            ));
        }
    }
    v.sort();
    v
}

fn uniq_base(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "sig-gbi-{}-{}-{}",
        tag,
        std::process::id(),
        nanos + N.fetch_add(1, Ordering::Relaxed) as u128
    ))
}

type Tree = Vec<(String, String)>;

struct PairResult {
    gnu_tree: Tree,
    our_tree: Tree,
    gnu_stdout: String,
    our_stdout: String,
    gnu_rc: i32,
    our_rc: i32,
}

fn run_pair(args: &[&str]) -> PairResult {
    let base = uniq_base("run");
    let _ = fs::remove_dir_all(&base);
    let ga = base.join("gnu");
    let oa = base.join("ours");
    fixture(&ga);
    fixture(&oa);
    let g = Command::new("/usr/bin/dpkg-genbuildinfo")
        .args(args)
        .current_dir(&ga)
        .output()
        .unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_dpkg-genbuildinfo"))
        .args(args)
        .current_dir(&oa)
        .output()
        .unwrap();
    let gs = snapshot(&ga);
    let os = snapshot(&oa);
    let _ = fs::remove_dir_all(&base);
    PairResult {
        gnu_tree: gs,
        our_tree: os,
        gnu_stdout: normalize(&String::from_utf8_lossy(&g.stdout)),
        our_stdout: normalize(&String::from_utf8_lossy(&o.stdout)),
        gnu_rc: g.status.code().unwrap_or(-1),
        our_rc: o.status.code().unwrap_or(-1),
    }
}

#[test]
fn e2e_default_full_build_matches_reference() {
    let r = run_pair(&["-ccontrol", "-ldebian.changelog", "-ffiles", "-uupload"]);
    assert_eq!(r.gnu_rc, r.our_rc);
    assert_eq!(r.gnu_stdout, r.our_stdout);
    assert_eq!(r.gnu_tree, r.our_tree, "tree mismatch");
}

#[test]
fn e2e_build_types_match_reference() {
    for b in ["source", "binary", "any", "all", "full"] {
        let r = run_pair(&[
            "-ccontrol",
            "-ldebian.changelog",
            "-ffiles",
            "-uupload",
            &format!("--build={}", b),
        ]);
        assert_eq!(r.gnu_rc, r.our_rc, "--build={}", b);
        assert_eq!(r.gnu_stdout, r.our_stdout, "--build={}", b);
        assert_eq!(r.gnu_tree, r.our_tree, "--build={} tree mismatch", b);
    }
}

#[test]
fn e2e_output_file_basename_in_files_list() {
    // -O<path>: files list gains basename(<path>), output lands there.
    let r = run_pair(&[
        "-ccontrol",
        "-ldebian.changelog",
        "-ffiles",
        "-uupload",
        "-Osub/dir.buildinfo",
    ]);
    assert_eq!(r.gnu_rc, r.our_rc);
    assert_eq!(r.gnu_stdout, r.our_stdout);
    assert_eq!(r.gnu_tree, r.our_tree);
}

#[test]
fn e2e_stdout_output_matches_reference() {
    let r = run_pair(&[
        "-ccontrol",
        "-ldebian.changelog",
        "-ffiles",
        "-uupload",
        "-O",
    ]);
    assert_eq!(r.gnu_rc, r.our_rc);
    assert_eq!(r.gnu_stdout, r.our_stdout, "stdout buildinfo mismatch");
    assert_eq!(r.gnu_tree, r.our_tree);
}

#[test]
fn e2e_error_paths_match_reference() {
    // unknown option
    let base = uniq_base("err");
    let _ = fs::remove_dir_all(&base);
    let ga = base.join("gnu");
    let oa = base.join("ours");
    fixture(&ga);
    fixture(&oa);
    for args in [
        vec!["--bogus"],
        vec!["--build=bogus"],
        vec!["-cnonexistent", "-ldebian.changelog"],
    ] {
        let g = Command::new("/usr/bin/dpkg-genbuildinfo")
            .args(&args)
            .current_dir(&ga)
            .output()
            .unwrap();
        let o = Command::new(env!("CARGO_BIN_EXE_dpkg-genbuildinfo"))
            .args(&args)
            .current_dir(&oa)
            .output()
            .unwrap();
        // program name differs; compare after stripping it
        let strip = |b: &[u8]| {
            let s = String::from_utf8_lossy(b).into_owned();
            s.replace("/usr/bin/dpkg-genbuildinfo", "PROG")
                .replace("dpkg-genbuildinfo", "PROG")
        };
        assert_eq!(strip(&g.stderr), strip(&o.stderr), "args={:?}", args);
        assert_eq!(g.status.code(), o.status.code(), "args={:?}", args);
    }
    let _ = fs::remove_dir_all(&base);
}

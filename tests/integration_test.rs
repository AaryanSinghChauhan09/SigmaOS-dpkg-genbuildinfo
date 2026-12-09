use sigmaos_dpkg_genbuildinfo::*;

#[test]
fn arrange_files_act_parse_assert_fields() {
    let text = "probe_2.0-1.dsc source optional\nprobe_2.0-1_amd64.deb utils optional arch=amd64\nrawfile.tar.gz utils optional\n";
    let files = parse_files_list(text).unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(files[0].filename, "probe_2.0-1.dsc");
    // .dsc has a single underscore -> does NOT match the common
    // name_version_arch.ext pattern; parsed as a bare filename.
    assert_eq!(files[0].package, None);
    assert_eq!(files[0].arch, None);
    assert_eq!(files[1].arch.as_deref(), Some("amd64"));
    assert_eq!(
        files[1].attrs.get("arch").map(String::as_str),
        Some("amd64")
    );
    assert_eq!(files[2].package, None); // no common pattern -> bare filename
}

#[test]
fn arrange_changelog_act_parse_assert_version() {
    let cl = "probe (2.0-1) unstable; urgency=medium\n\n  * thing\n\n -- A <a@b>  Mon, 01 Jan 2024 00:00:00 +0000\n";
    assert_eq!(
        parse_changelog_header(cl),
        Some(("probe".into(), "2.0-1".into()))
    );
    let ctl =
        "Source: probe\nVersion: 9.9\n\nPackage: probe\nArchitecture: amd64\nDescription: x\n y\n";
    let f = parse_control_fields(ctl);
    assert_eq!(f[0].0, "Source");
}

#[test]
fn arrange_deps_act_eval_assert_names() {
    let v = "debhelper-compat (= 13), libfoo-dev (>= 1.0) | libfoo-dev2, cmake [amd64] <nocheck>";
    // every OR alternative is returned, like dpkg-genbuildinfo's
    // append_deps ("we cannot know which package was effectively used")
    assert_eq!(
        dep_names(v),
        vec!["debhelper-compat", "libfoo-dev", "libfoo-dev2", "cmake"]
    );
    let mut db = InstalledDb::new();
    db.insert(
        "debhelper-compat".into(),
        InstalledPkg {
            version: "13".into(),
            deps: vec![],
            provides: vec![],
            essential: false,
        },
    );
    db.insert(
        "cmake".into(),
        InstalledPkg {
            version: "3.25".into(),
            deps: vec![],
            provides: vec![],
            essential: false,
        },
    );
    let fields = vec![("Build-Depends".to_string(), v.to_string())];
    let deps = installed_build_depends(&fields, &["Build-Depends"], &db);
    assert_eq!(deps, vec!["cmake (= 3.25)", "debhelper-compat (= 13)"]);
}

#[test]
fn arrange_deps_act_eval_assert_closure_seeds_and_virtual() {
    // Arrange: essential pkg, build-essential with a dep, virtual provider
    let mut db = InstalledDb::new();
    db.insert(
        "build-essential".into(),
        InstalledPkg {
            version: "12.10".into(),
            deps: vec!["gcc".into()],
            provides: vec![],
            essential: false,
        },
    );
    db.insert(
        "gcc".into(),
        InstalledPkg {
            version: "13".into(),
            deps: vec![],
            provides: vec![],
            essential: false,
        },
    );
    db.insert(
        "debhelper".into(),
        InstalledPkg {
            version: "13.14".into(),
            deps: vec![],
            provides: vec!["debhelper-compat".into()],
            essential: false,
        },
    );
    db.insert(
        "libc6".into(),
        InstalledPkg {
            version: "2.39".into(),
            deps: vec![],
            provides: vec![],
            essential: true,
        },
    );
    let fields = vec![(
        "Build-Depends".to_string(),
        "debhelper-compat (= 13)".to_string(),
    )];

    // Act
    let deps = installed_build_depends(&fields, &["Build-Depends"], &db);

    // Assert: essential seed, builtin build-essential seed + its closure,
    // and the virtual debhelper-compat resolved to its provider.
    for want in [
        "build-essential (= 12.10)",
        "gcc (= 13)",
        "debhelper (= 13.14)",
        "libc6 (= 2.39)",
    ] {
        assert!(deps.iter().any(|d| d == want), "missing {}", want);
    }
    assert!(!deps.iter().any(|d| d.contains("debhelper-compat")));
}

#[test]
fn arrange_generate_act_build_assert_source_buildinfo() {
    let dir = std::env::temp_dir().join(format!("gbi-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // fake .dsc
    std::fs::write(dir.join("probe_2.0-1.dsc"), "Format: 3.0 (native)\n").unwrap();
    let control = "Source: probe\nVersion: 2.0-1\nBuild-Depends: debhelper-compat\n\nPackage: probe\nArchitecture: amd64\nDescription: x\n y\n";
    let changelog =
        "probe (2.0-1) unstable; urgency=medium\n\n -- A <a@b>  Mon, 01 Jan 2024 00:00:00 +0000\n";
    let mut db = InstalledDb::new();
    db.insert(
        "debhelper-compat".into(),
        InstalledPkg {
            version: "13".into(),
            deps: vec![],
            provides: vec![],
            essential: false,
        },
    );
    let bi = generate(
        control,
        changelog,
        &[],
        &dir,
        BuildTypes::parse("source").unwrap(),
        &db,
    )
    .unwrap();
    assert!(bi.text.contains("Format: 1.0"));
    assert!(bi.text.contains("Architecture: source"));
    assert!(bi.text.contains("Version: 2.0-1"));
    assert!(bi.text.contains("probe_2.0-1.dsc"));
    assert!(bi.text.contains("debhelper-compat (= 13)"));
    assert_eq!(bi.filename, "probe_2.0-1_source.buildinfo");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn arrange_generate_act_build_assert_binary_requires_debs() {
    let dir = std::env::temp_dir().join(format!("gbi2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("probe_2.0-1_amd64.deb"), "!<arch>\n").unwrap();
    let control = "Source: probe\nVersion: 2.0-1\n\nPackage: probe\nArchitecture: amd64\nDescription: x\n y\n";
    let changelog =
        "probe (2.0-1) unstable; urgency=medium\n\n -- A <a@b>  Mon, 01 Jan 2024 00:00:00 +0000\n";
    // no files list -> error like real tool
    let err = generate(
        control,
        changelog,
        &[],
        &dir,
        BuildTypes::parse("binary").unwrap(),
        &InstalledDb::new(),
    );
    assert!(err.is_err());
    // with files list -> checksums the deb, Binary field set
    let files = parse_files_list("probe_2.0-1_amd64.deb utils optional\n").unwrap();
    let bi = generate(
        control,
        changelog,
        &files,
        &dir,
        BuildTypes::parse("binary").unwrap(),
        &InstalledDb::new(),
    )
    .unwrap();
    assert!(bi.text.contains("Binary: probe"));
    assert!(bi.text.contains("Architecture: amd64"));
    assert!(bi.text.contains("probe_2.0-1_amd64.deb"));
    std::fs::remove_dir_all(&dir).ok();
}

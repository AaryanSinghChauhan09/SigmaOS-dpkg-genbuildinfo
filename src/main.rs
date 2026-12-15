#![forbid(unsafe_code)]
//! dpkg-genbuildinfo — generate a .buildinfo file.

use sigmaos_dpkg_genbuildinfo::{
    generate, parse_files_list, BuildTypes, DistFile, InstalledDb, InstalledPkg,
};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: dpkg-genbuildinfo [--build=type[,...]] [-c control] [-l changelog] [-f files] [-u dir] [-O[out]]";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn help() -> ! {
    println!("{USAGE}");
    std::process::exit(0);
}

fn installed_db() -> InstalledDb {
    let mut db = InstalledDb::new();
    if let Ok(o) = std::process::Command::new("dpkg-query")
        .args([
            "-W",
            "-f=${Package}\t${db:Status-Status}\t${Version}\t${Depends}\t${Pre-Depends}\t${Provides}\t${Essential}\n",
        ])
        .output()
    {
        for line in String::from_utf8_lossy(&o.stdout).lines() {
            let mut it = line.split('\t');
            let name = it.next().unwrap_or("");
            let status = it.next().unwrap_or("");
            let ver = it.next().unwrap_or("");
            if status != "installed" || name.is_empty() {
                continue;
            }
            let deps: Vec<String> = [it.next().unwrap_or(""), it.next().unwrap_or("")]
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            // Provides entries may carry ` (= version)` — keep bare names.
            let provides: Vec<String> = it
                .next()
                .unwrap_or("")
                .split(',')
                .map(|s| s.split('(').next().unwrap_or("").trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let essential = it.next().unwrap_or("").trim() == "yes";
            db.insert(
                name.to_string(),
                InstalledPkg {
                    version: ver.to_string(),
                    deps,
                    provides,
                    essential,
                },
            );
        }
    }
    db
}

fn main() -> ExitCode {
    let mut control = PathBuf::from("debian/control");
    let mut changelog = PathBuf::from("debian/changelog");
    let mut files_list: Option<PathBuf> = None;
    let mut upload_dir = PathBuf::from("..");
    let mut build_arg = "full".to_string();
    let mut output: Option<Option<PathBuf>> = None; // Some(None)=stdout, Some(Some)=file

    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if let Some(v) = a.strip_prefix("--build=") {
            build_arg = v.to_string();
        } else {
            match a.as_str() {
                "-c" => control = PathBuf::from(args.next().unwrap_or_else(|| usage())),
                "-l" => changelog = PathBuf::from(args.next().unwrap_or_else(|| usage())),
                "-f" => files_list = Some(PathBuf::from(args.next().unwrap_or_else(|| usage()))),
                "-u" => upload_dir = PathBuf::from(args.next().unwrap_or_else(|| usage())),
                _ if a.starts_with("-c") => control = PathBuf::from(&a[2..]),
                _ if a.starts_with("-l") => changelog = PathBuf::from(&a[2..]),
                _ if a.starts_with("-f") => files_list = Some(PathBuf::from(&a[2..])),
                _ if a.starts_with("-u") => upload_dir = PathBuf::from(&a[2..]),
                "-O" => output = Some(None),
                _ if a.starts_with("-O") => output = Some(Some(PathBuf::from(&a[2..]))),
                "-h" | "--help" => help(),
                "--version" => {
                    println!("dpkg-genbuildinfo (SigmaOS) 0.1.0");
                    return ExitCode::SUCCESS;
                }
                s if s.starts_with('-') => {
                    eprintln!("dpkg-genbuildinfo: error: unknown option '{}'", s);
                    usage()
                }
                _ => usage(),
            }
        }
    }
    let build = match BuildTypes::parse(&build_arg) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("dpkg-genbuildinfo: error: {}", e);
            return ExitCode::from(25);
        }
    };

    let read = |p: &Path| -> Result<String, ExitCode> {
        fs_read(p).map_err(|e| {
            eprintln!(
                "dpkg-genbuildinfo: error: cannot open file {}: {}",
                p.display(),
                e
            );
            ExitCode::from(25)
        })
    };
    let control_text = match read(&control) {
        Ok(t) => t,
        Err(c) => return c,
    };
    let changelog_text = match read(&changelog) {
        Ok(t) => t,
        Err(c) => return c,
    };

    // files list: -f, else debian/files beside the control file
    let fl_path = files_list.unwrap_or_else(|| {
        control
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("files")
    });
    let files: Vec<DistFile> = if fl_path.exists() {
        match read(&fl_path) {
            Ok(t) => match parse_files_list(&t) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("dpkg-genbuildinfo: error: {}", e);
                    return ExitCode::from(25);
                }
            },
            Err(c) => return c,
        }
    } else {
        Vec::new()
    };

    let db = installed_db();
    match generate(
        &control_text,
        &changelog_text,
        &files,
        &upload_dir,
        build,
        &db,
    ) {
        Ok(bi) => {
            let dest = match output {
                Some(None) | None => {
                    // default: write <name> in upload dir? real default
                    // writes to upload dir; -O alone = stdout.
                    match output {
                        Some(None) => None,
                        None => Some(upload_dir.join(&bi.filename)),
                        _ => unreachable!(),
                    }
                }
                Some(Some(p)) => Some(p),
            };
            match dest {
                None => print!("{}", bi.text),
                Some(p) => {
                    if let Err(e) = std::fs::write(&p, &bi.text) {
                        eprintln!(
                            "dpkg-genbuildinfo: error: cannot write {}: {}",
                            p.display(),
                            e
                        );
                        return ExitCode::FAILURE;
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("dpkg-genbuildinfo: error: {}", e);
            ExitCode::from(25)
        }
    }
}

fn fs_read(p: &Path) -> Result<String, std::io::Error> {
    std::fs::read_to_string(p)
}

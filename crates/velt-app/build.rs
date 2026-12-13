use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(status) = Command::new("rc.exe").arg("/?").output()
        && (status.status.success() || !status.stdout.is_empty() || !status.stderr.is_empty())
    {
        return Some(PathBuf::from("rc.exe"));
    }
    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let Ok(entries) = std::fs::read_dir(kits_bin) else {
        return None;
    };
    let mut versions: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.join("x64").join("rc.exe").is_file())
        .collect();
    versions.sort();
    versions.pop().map(|p| p.join("x64").join("rc.exe"))
}

fn escape_rc_path(p: &Path) -> String {
    p.canonicalize()
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .replace("\\\\?\\", "")
        .replace('\\', "/")
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_path = manifest_dir
        .join("..")
        .join("..")
        .join("assets")
        .join("velt.ico");
    let manifest_path = manifest_dir.join("velt.manifest");
    println!("cargo:rerun-if-changed={}", ico_path.display());
    println!("cargo:rerun-if-changed={}", manifest_path.display());

    let is_release = env::var("PROFILE").as_deref() == Ok("release");
    let has_ico = ico_path.is_file();
    let has_manifest = manifest_path.is_file() && is_release;
    if is_release && !has_manifest {
        panic!(
            "release build requires application manifest at {}",
            manifest_path.display()
        );
    }
    if !has_ico && !has_manifest {
        return;
    }

    let Some(rc_exe) = find_rc_exe() else {
        if is_release {
            panic!("rc.exe not found; release build must embed RT_MANIFEST");
        }
        println!("cargo:warning=rc.exe not found; skipping Windows resource embedding");
        return;
    };

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_file = out_dir.join("velt.rc");
    let res_file = out_dir.join("velt.res");

    let mut rc_script = String::new();
    if has_ico {
        rc_script.push_str(&format!("1 ICON \"{}\"\n", escape_rc_path(&ico_path)));
    }
    if has_manifest {
        rc_script.push_str(&format!("1 24 \"{}\"\n", escape_rc_path(&manifest_path)));
    }
    std::fs::write(&rc_file, rc_script).unwrap();

    let status = Command::new(rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status()
        .expect("failed to run rc.exe");
    assert!(status.success(), "rc.exe failed");
    // Link only into the `velt` binary so `cargo test` runs without UAC elevation.
    println!("cargo:rustc-link-arg-bin=velt={}", res_file.display());
}

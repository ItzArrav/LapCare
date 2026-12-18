// Embeds the LapCare icon into the .exe so Explorer, the taskbar and
// shortcuts show the logo even when the window is not open.
fn main() {
    println!("cargo:rerun-if-changed=assets/lapcare.rc");
    println!("cargo:rerun-if-changed=assets/lapcare.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = match std::env::var("OUT_DIR") {
        Ok(v) => std::path::PathBuf::from(v),
        Err(_) => return,
    };
    let obj = out.join("lapcare_icon.o");
    let _ = std::fs::remove_file(&obj);

    // windres ships with the MinGW toolchain used by the gnu target. It needs
    // a C preprocessor; on machines without gcc we feed the tiny .rc through
    // `cat` from Git for Windows instead (the .rc has no includes/macros).
    let mut attempts: Vec<Option<String>> = vec![None];
    for cand in [
        r"C:\Program Files\Git\usr\bin\cat.exe",
        r"C:\Program Files\Git\mingw64\usr\bin\cat.exe",
        r"C:\Program Files (x86)\Git\usr\bin\cat.exe",
        r"C:\msys64\usr\bin\cat.exe",
    ] {
        if std::path::Path::new(cand).exists() {
            attempts.push(Some(cand.to_owned()));
        }
    }

    for pre in attempts {
        let mut cmd = std::process::Command::new("windres");
        if let Some(p) = &pre {
            cmd.arg(format!("--preprocessor={p}"));
        }
        cmd.args(["assets/lapcare.rc", "-O", "coff", "-o"]).arg(&obj);
        if let Ok(status) = cmd.status() {
            if status.success() && obj.metadata().map(|m| m.len() > 0).unwrap_or(false) {
                println!("cargo:rustc-link-arg-bins={}", obj.display());
                return;
            }
        }
    }
}

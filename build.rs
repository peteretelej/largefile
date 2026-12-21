use std::{env, fs, io, path::PathBuf};

fn main() -> io::Result<()> {
    println!("cargo::rerun-if-changed=windows/legacy.py");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
        fs::copy("windows/legacy.py", out.join("main.py"))?;
        fs::write(out.join("largefile_legacy.pth"), "_largefile_legacy\n")?;
    }
    Ok(())
}

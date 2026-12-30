use std::fs;
use std::path::{Path, PathBuf};

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn main() {
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let dst = out_dir.join("web_dist");
    let _ = fs::remove_dir_all(&dst);
    fs::create_dir_all(&dst).expect("create web_dist");

    println!("cargo:rerun-if-changed=web/dist");
    let src = Path::new("web/dist");
    let index = src.join("index.html");
    if index.exists() {
        println!("cargo:rerun-if-changed=web/dist/index.html");
        copy_dir(src, &dst).expect("copy web/dist");
    } else {
        fs::write(
            dst.join("index.html"),
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Rustabars</title></head><body><h1>Rustabars Web UI not built</h1><p>Build <code>rustabars/web</code> to embed the UI.</p></body></html>\n",
        )
        .expect("write fallback index.html");
    }
}

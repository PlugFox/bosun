//! Embed a previously built Vite bundle when the web feature is enabled.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var_os("CARGO_FEATURE_WEB").is_none() {
        return Ok(());
    }

    println!("cargo:rerun-if-env-changed=BOSUN_WEB_DIST");
    let manifest = env::current_dir()?;
    let root = manifest.join("../..");
    let dist = root.join(env::var_os("BOSUN_WEB_DIST").unwrap_or_else(|| "target/web/dist".into()));
    let fixture = manifest.join("src/web/fixture");
    let out = env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR");
    let out = Path::new(&out);
    println!("cargo:rerun-if-changed={}", dist.display());
    println!("cargo:rerun-if-changed={}", fixture.display());
    fs::write(
        out.join("web_assets.rs"),
        format!(
            "const DIST: &str = {:?};\nconst BUILT: &[Asset] = {};",
            utf8(&dist),
            entries(&dist)?
        ),
    )?;
    fs::write(out.join("web_fixture.rs"), entries(&fixture)?)?;
    Ok(())
}

fn utf8(path: &Path) -> &str {
    path.to_str().expect("web asset paths must be UTF-8")
}

fn entries(dir: &Path) -> io::Result<String> {
    if !dir.join("index.html").try_exists()? {
        return Ok("&[]".to_owned());
    }
    let mut files = vec![("index.html".to_owned(), "text/html; charset=utf-8")];
    let assets = dir.join("assets");
    if assets.try_exists()? {
        for entry in fs::read_dir(assets)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let name = utf8(Path::new(&name));
            let content_type = match Path::new(name).extension().and_then(|ext| ext.to_str()) {
                Some("js" | "mjs") => "text/javascript; charset=utf-8",
                Some("css") => "text/css; charset=utf-8",
                _ => "application/octet-stream",
            };
            files.push((format!("assets/{name}"), content_type));
        }
    }
    files.sort_unstable();
    let mut source = String::from("&[\n");
    for (name, content_type) in files {
        let path = dir.join(&name);
        writeln!(
            source,
            "    Asset {{ name: {name:?}, content_type: {content_type:?}, bytes: include_bytes!({:?}) }},",
            utf8(&path)
        )
        .expect("writing to a String succeeds");
    }
    source.push(']');
    Ok(source)
}

//! Embeds the application icon (resource id 1, which gpui also uses as the window icon) and sets
//! `SELACHI_BUILD_DATE` / `SELACHI_UI_LIB` for "Acerca de".

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?).join("../..");
    let lock = root.join("Cargo.lock");
    // Rerun when the version or the dependencies change, not on every build: the date is the
    // build that produced this version.
    println!("cargo:rerun-if-changed={}", lock.display());
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rustc-env=SELACHI_BUILD_DATE={}", today_utc());
    let lock = std::fs::read_to_string(&lock).unwrap_or_default();
    println!("cargo:rustc-env=SELACHI_UI_LIB={}", ui_lib(&lock));
    #[cfg(windows)]
    {
        use std::path::PathBuf;

        let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
        let ico = manifest.join("../../assets/app-icon/icon.ico");
        println!("cargo:rerun-if-changed={}", ico.display());
        let out = PathBuf::from(std::env::var("OUT_DIR")?);
        let rc = out.join("selachi.rc");
        let ico = ico.canonicalize().unwrap_or(ico);
        // rc.exe wants forward slashes and no verbatim (`\\?\`) prefix.
        let ico_path = ico.display().to_string();
        let ico_path = ico_path
            .strip_prefix("\\\\?\\")
            .unwrap_or(&ico_path)
            .replace('\\', "/");
        std::fs::write(&rc, format!("1 ICON \"{ico_path}\"\n"))?;
        embed_resource::compile(&rc, embed_resource::NONE)
            .manifest_optional()
            .map_err(|e| format!("embedding the icon resource failed: {e}"))?;
    }
    Ok(())
}

/// `YYYY-MM-DD` (UTC) of now.
fn today_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // days since 1970-01-01 to a civil date (Howard Hinnant's algorithm)
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `v0.1.0 · fae5446` from the `mk_ui` entry of Cargo.lock; `local` when a path patch replaces
/// the git source.
fn ui_lib(lock: &str) -> String {
    let Some(pkg) = lock
        .split("[[package]]")
        .find(|p| p.contains("name = \"mk_ui\""))
    else {
        return "?".into();
    };
    let field = |key: &str| {
        pkg.lines()
            .find_map(|l| l.strip_prefix(key))
            .map(|v| v.trim().trim_matches('"').to_string())
    };
    let version = field("version = ").unwrap_or_else(|| "?".into());
    let rev = field("source = ")
        .and_then(|s| s.rsplit_once('#').map(|(_, r)| r.chars().take(7).collect::<String>()))
        .unwrap_or_else(|| "local".into());
    format!("v{version} · {rev}")
}

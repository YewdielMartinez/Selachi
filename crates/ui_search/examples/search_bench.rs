//! Times a real project search and prints an approximate memory figure (Windows).
//!
//! `cargo run --example search_bench -p ui_search -- <root> <query>`
//!
//! It uses the same engine the panel uses (parallel `ignore` walk, `.gitignore` on, 10 000 match
//! cap) and reads its own peak working set with PowerShell, so the report can quote both numbers
//! without a profiler.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use ui_search::engine::{MAX_FILE_BYTES, MAX_MATCHES, SearchOptions, collect};

fn own_memory_kib(label: &str) -> Option<u64> {
    let exe = if cfg!(windows) { "powershell" } else { "sh" };
    let script = if cfg!(windows) {
        format!("(Get-Process -Id {}).{label}", std::process::id())
    } else {
        return None;
    };
    let out = Command::new(exe)
        .args(["-NoProfile", "-Command", &script])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .ok()
        .map(|bytes| bytes / 1024)
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let root = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let query = args
        .next()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "fn ".to_owned());

    let options = SearchOptions {
        text: query.clone(),
        ..SearchOptions::default()
    };
    let cancel = AtomicBool::new(false);

    let started = Instant::now();
    let (files, outcome) = match collect(&root, &options, &cancel) {
        Ok(result) => result,
        Err(e) => {
            eprintln!("search failed: {e}");
            std::process::exit(1);
        }
    };
    let elapsed = started.elapsed();

    println!("root:      {}", root.display());
    println!("query:     {query:?}");
    println!("matches:   {} (cap {MAX_MATCHES})", outcome.matches);
    println!("files:     {}", outcome.files);
    println!(
        "bytes cap: {} MiB per file; truncated: {}",
        MAX_FILE_BYTES / (1024 * 1024),
        outcome.truncated
    );
    println!("elapsed:   {:.1} ms", elapsed.as_secs_f64() * 1000.0);
    println!("returned:  {} file groups", files.len());
    if let Some(kib) = own_memory_kib("PeakWorkingSet64") {
        println!("peak RAM:  {:.1} MiB (process, peak working set)", kib as f64 / 1024.0);
    }
    if let Some(kib) = own_memory_kib("WorkingSet64") {
        println!("RAM now:   {:.1} MiB (process, working set)", kib as f64 / 1024.0);
    }
}

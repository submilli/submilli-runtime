use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fs, io};

fn main() -> io::Result<()> {
    println!("cargo:rustc-check-cfg=cfg(skip_http_tests)");
    println!("cargo:rerun-if-env-changed=SUBMILLI_SKIP_HTTP_TESTS");
    if env::var_os("SUBMILLI_SKIP_HTTP_TESTS").is_some_and(|value| value == "1") {
        println!("cargo:rustc-cfg=skip_http_tests");
    }
    write_build_day()
}

/// Writes the UTC day of this build, in days since the Unix epoch, for the
/// usage count, which counts nothing while the clock reads an earlier day.
/// `SOURCE_DATE_EPOCH` sets it for a reproducible build. Cargo runs this
/// again only when a variable it reads changes, a new usage key included, so
/// a build that can send has a fresh day. Another build can keep an older
/// day, which only loosens the rule.
fn write_build_day() -> io::Result<()> {
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    println!("cargo:rerun-if-env-changed=SUBMILLI_USAGE_KEY");
    let seconds = env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|seconds| seconds.trim().parse::<u64>().ok())
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_secs())
        });
    let out_dir =
        PathBuf::from(env::var_os("OUT_DIR").ok_or_else(|| io::Error::other("OUT_DIR is unset"))?);
    fs::write(out_dir.join("build_day.rs"), (seconds / 86_400).to_string())
}

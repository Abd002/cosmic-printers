//! Finds out which CUPS `cups-rs` builds against.

fn main() {
    println!("cargo:rustc-check-cfg=cfg(cups2)");

    let cups3 = pkg_config::Config::new()
        .cargo_metadata(false)
        .env_metadata(true)
        .probe("cups3");
    if cups3.is_err() {
        println!("cargo:rustc-cfg=cups2");
    }
}

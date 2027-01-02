//! The install service's executable (`lib.rs` says what it does).

#[cfg(target_os = "macos")]
fn main() {
    beebeeb_update_install::serve(beebeeb_update_install::shipped_check())
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("beebeeb-update-install is a service of the Mac app");
    std::process::exit(2);
}

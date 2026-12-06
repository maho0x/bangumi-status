fn main() {
    // The target triple selects this build's asset in a release manifest.
    println!("cargo:rustc-env=BGS_TARGET={}", std::env::var("TARGET").expect("cargo sets TARGET"));
    // Release builds embed the minisign public key their binaries are
    // signed with; builds without one never self-update.
    println!("cargo:rerun-if-env-changed=BGS_RELEASE_PUBKEY");
    println!("cargo:rerun-if-env-changed=BGS_VERSION");
}

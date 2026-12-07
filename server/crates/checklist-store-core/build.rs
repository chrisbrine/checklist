fn main() {
    // SQLx embeds existing files. This also invalidates the build when a migration is added.
    println!("cargo:rerun-if-changed=migrations");
}

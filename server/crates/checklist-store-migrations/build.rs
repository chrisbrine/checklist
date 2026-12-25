fn main() {
    // SQLx embeds existing files via include_str!. Watching the directory
    // also invalidates this crate when a migration is added or removed.
    println!("cargo:rerun-if-changed=../checklist-store-core/migrations");
}

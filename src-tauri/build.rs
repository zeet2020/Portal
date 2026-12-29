fn main() {
    println!("cargo:rerun-if-env-changed=PORTAL_VERSION");
    tauri_build::build()
}

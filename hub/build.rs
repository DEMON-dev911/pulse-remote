fn main() {
    // Without this, a hub compiled before the dashboard would keep serving nothing.
    println!("cargo:rerun-if-changed=../dashboard/dist");
}

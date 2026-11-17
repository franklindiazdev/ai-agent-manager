fn main() {
    // The compiled web interface is embedded in the program, but its files are
    // no source files that Cargo watches.
    println!("cargo:rerun-if-changed=web/dist");
}

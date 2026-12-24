fn main() {
    // Without this, a release build doesn't notice files that are added to a folder, and keeps
    // using the assets that it embedded before.
    println!("cargo:rerun-if-changed=../../assets");
}

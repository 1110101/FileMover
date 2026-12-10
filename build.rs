fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/filemover.ico");
    println!("cargo:rerun-if-changed=assets/FileMover.exe.manifest");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon("assets/filemover.ico")
        .set_manifest_file("assets/FileMover.exe.manifest")
        .set_language(0x0409)
        .set("CompanyName", "FileMover")
        .set("FileDescription", "Automatic File Organizer")
        .set("InternalName", "FileMover")
        .set("OriginalFilename", "FileMover.exe")
        .set("ProductName", "FileMover")
        .set("LegalCopyright", "Copyright (c) 2026");

    // Only the application binary gets the resources, test binaries stay plain
    if let Err(error) = resource.compile_for("FileMover") {
        panic!("failed to compile Windows resources: {error}");
    }
}

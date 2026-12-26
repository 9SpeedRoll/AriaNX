fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=aria-link.rc");
    println!("cargo:rerun-if-changed=aria-link.ico");
    embed_resource::compile_for("aria-link.rc", ["aria-link"], embed_resource::NONE)
        .manifest_required()
        .expect("Cannot embed the Aria Link Windows icon");
}

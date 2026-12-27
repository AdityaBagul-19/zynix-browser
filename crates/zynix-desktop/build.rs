fn main() {
    slint_build::compile("ui/app.slint").expect("compile Slint UI");
    println!("cargo:rerun-if-changed=ui");
}

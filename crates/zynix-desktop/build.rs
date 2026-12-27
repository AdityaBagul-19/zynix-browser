fn main() {
    slint_build::compile("ui/app.slint").expect("compile Slint UI");
    println!("cargo:rerun-if-changed=ui");

    // Copy WebView2Loader.dll next to the output binary so zynix.exe can find it
    // at runtime. webview2-com-sys extracts WebView2Loader.dll into its build
    // output directory (OUT_DIR/x64/WebView2Loader.dll).
    if let Err(e) = copy_webview2_loader_dll() {
        eprintln!("Warning: could not copy WebView2Loader.dll: {e}");
    }
}

/// Locate WebView2Loader.dll from the webview2-com-sys build output and copy it
/// next to the compiled zynix.exe binary.
fn copy_webview2_loader_dll() -> Result<(), Box<dyn std::error::Error>> {
    // OUT_DIR for zynix-desktop:
    //   target/{triple}/{profile}/build/zynix-desktop-{hash}/out
    // The output binary goes to:
    //   target/{triple}/{profile}/zynix.exe
    let out_dir = std::env::var("OUT_DIR")?;
    let out_path = std::path::Path::new(&out_dir);

    // Go up 5 levels: out -> zynix-desktop-{hash} -> build -> release
    let profile_dir = out_path
        .ancestors()
        .nth(4)
        .ok_or("could not find profile dir from OUT_DIR")?;

    // Find webview2-com-sys build output under {profile}/build/webview2-com-sys/{hash}/
    let sys_build_dir = profile_dir.join("build").join("webview2-com-sys");
    if !sys_build_dir.exists() {
        return Ok(());
    }

    let mut dll_path = None;
    for entry in std::fs::read_dir(&sys_build_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            let candidate = path.join("out").join("x64").join("WebView2Loader.dll");
            if candidate.exists() {
                dll_path = Some(candidate);
                break;
            }
        }
    }

    let Some(dll_path) = dll_path else {
        return Ok(());
    };

    // Copy DLL next to the output binary
    let dest = profile_dir.join("WebView2Loader.dll");
    std::fs::copy(&dll_path, &dest)?;
    println!("cargo:warning=Copied WebView2Loader.dll to {:?}", dest);

    Ok(())
}

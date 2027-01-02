//! On Windows, stages the WinUI runtime next to the program and gives it an icon.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/clipsync.ico");
    #[cfg(windows)]
    {
        windows_reactor_setup::as_self_contained();
        winresource::WindowsResource::new()
            .set_icon("assets/clipsync.ico")
            .compile()
            .expect("cannot embed the icon");
    }
}

//! Windows: the program carries NDM's icon (Explorer, the taskbar, shortcuts) and its version.

fn main() {
    println!("cargo:rerun-if-changed=../../packaging/icons/ndm.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../packaging/icons/ndm.ico")
            .set("ProductName", "NDM")
            .set("FileDescription", "NDM");
        if let Err(e) = res.compile() {
            println!("cargo:warning=the program gets no icon: {e}");
        }
    }
}

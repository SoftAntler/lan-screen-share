fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() == "windows" {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "LAN Screen Share");
        res.set("FileDescription", "LAN Screen Share — SoftAntler");
        res.set("CompanyName", "SoftAntler");
        res.set("LegalCopyright", "Copyright (c) SoftAntler");
        res.set("OriginalFilename", "lan-screen-share.exe");
        res.compile().expect("failed to compile Windows resources");
    }
}

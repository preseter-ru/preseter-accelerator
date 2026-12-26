fn main() {
    #[cfg(windows)]
    {
        let ico = std::path::Path::new("installer/preseter-logo.ico");
        println!("cargo:rerun-if-changed=installer/preseter-logo.ico");
        if ico.exists() {
            let mut res = winresource::WindowsResource::new();
            res.set_icon("installer/preseter-logo.ico");
            res.set("ProductName", "Ускоритель Пресетер");
            res.set("FileDescription", "Ускоритель Пресетер");
            res.set("CompanyName", "Пресетер");
            let _ = res.compile();
        }
    }
}

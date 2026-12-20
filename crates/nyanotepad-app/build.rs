fn main() {
    #[cfg(windows)]
    {
        let icon_path = "../../packaging/icons/icon.ico";
        println!("cargo:rerun-if-changed={icon_path}");
        let mut res = winresource::WindowsResource::new();
        res.set_icon(icon_path);
        res.set("ProductName", "NyaNotepad");
        res.set("FileDescription", "NyaNotepad Text Editor");
        res.set("CompanyName", "stevennight");
        if let Err(err) = res.compile() {
            panic!("failed to compile Windows icon resource: {err}");
        }
    }
}

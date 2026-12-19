//! Ícone e informações de versão do `lintel.exe` (Explorer, Gerenciador de Tarefas, atalhos).

fn main() {
    println!("cargo:rerun-if-changed=assets/lintel.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/lintel.ico").set("ProductName", "Lintel").set("FileDescription", "Lintel");
        res.compile().expect("não deu para embutir o ícone (rc.exe do Windows SDK)");
    }
}

use std::path::Path;

fn main() {
    let dist_index = Path::new("../../../dist/listrun/index.html");
    if !dist_index.is_file() {
        panic!(
            "ListRun frontend bundle is missing at {}. Run `npm run build:ui -- --production` first.",
            dist_index.display()
        );
    }
    println!("cargo:rerun-if-changed=../../../dist/listrun/index.html");
    tauri_build::build();
}

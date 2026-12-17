use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=dist");
    let index_path = Path::new("dist").join("index.html");
    if !index_path.exists() {
        panic!(
            "Frontend assets missing at host-agent/dist/index.html. Run `npm install && npm run build` inside web-client/ first."
        );
    }
}

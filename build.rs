use std::{env, fs, path::Path};

const FILES: [&str; 5] = [
    "account.html",
    "account.js",
    "account.css",
    "passkeys.html",
    "passkeys.js",
];

fn main() {
    let out = env::var("OUT_DIR").unwrap();
    let dist = Path::new("web/dist");
    let built = dist.exists();
    println!("cargo::rerun-if-changed=build.rs");
    println!(
        "cargo::rerun-if-changed={}",
        if built { "web/dist" } else { "web" }
    );
    if !built {
        println!("cargo::warning=web/dist is missing: the server will have no web pages");
    }
    for file in FILES {
        let body = if built {
            fs::read_to_string(dist.join(file)).unwrap_or_else(|e| panic!("web/dist/{file}: {e}"))
        } else if file.ends_with(".html") {
            "<!doctype html><meta charset=\"utf-8\"><title>Glitch Live Sync</title><p>화면을 빌드하지 않은 서버입니다. README의 개발 절을 확인하세요.</p>".into()
        } else {
            String::new()
        };
        fs::write(Path::new(&out).join(file), body).unwrap();
    }
}

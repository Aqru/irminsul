use std::path::Path;
use std::{env, fs};

use sha2::{Digest, Sha256};

/// The keys of the game are not kept here. They come from the authors of the library, the commit that this copy
/// was made of, and each has to be the very file that it was then.
const KEYS: &str = "https://raw.githubusercontent.com/konkers/auto-artifactarium/971b063d65e1ab8a6a411f25422c7a01d4af783c/keys";
const FILES: [(&str, &str); 2] = [
    (
        "private_key_4.pem",
        "c43fafade9dbc63440339fab24fa19d5ae78bc69e60d66ee956d951d6ff6392f",
    ),
    (
        "private_key_5.pem",
        "6a3fbd53387f9d13230f8558e40df18ad3a8fc11fc23da83a202eedc3bd70ce3",
    ),
];

fn is(bytes: &[u8], sum: &str) -> bool {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).eq(sum
        .as_bytes()
        .chunks(2)
        .map(|c| String::from_utf8_lossy(c).into_owned()))
}

async fn download(url: &str) -> Result<Vec<u8>, reqwest::Error> {
    let answer = reqwest::get(url).await?.error_for_status()?;
    Ok(answer.bytes().await?.to_vec())
}

#[tokio::main]
async fn main() {
    protobuf_codegen::Codegen::new()
        .pure()
        .cargo_out_dir("protos")
        .include("protos")
        .inputs(["protos/protos.proto"])
        .run_from_script();

    let out = env::var_os("OUT_DIR").unwrap();
    for (name, sum) in FILES {
        let path = Path::new(&out).join(name);
        if fs::read(&path).is_ok_and(|bytes| is(&bytes, sum)) {
            continue;
        }
        let url = format!("{KEYS}/{name}");
        let bytes = download(&url)
            .await
            .unwrap_or_else(|e| panic!("no key of the game, {url} was not downloaded: {e}"));
        assert!(
            is(&bytes, sum),
            "{url} is not the file that it was: its sha256 is another"
        );
        fs::write(&path, bytes).unwrap();
    }

    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=protos/protos.proto");
}

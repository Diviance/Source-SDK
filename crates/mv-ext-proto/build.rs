use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto/sourceext/v2/sourceext.proto");

    let fds = protox::compile(["sourceext/v2/sourceext.proto"], [PathBuf::from("proto")])?;

    tonic_prost_build::configure()
        .build_server(true)
        .build_client(true)
        .compile_fds(fds)?;

    Ok(())
}

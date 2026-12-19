use std::error::Error;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn Error>> {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    let schema_dir = manifest_dir.join("../contracts/schema");
    let schemas = [
        schema_dir.join("common.capnp"),
        schema_dir.join("divining.capnp"),
        schema_dir.join("factory.capnp"),
        schema_dir.join("ipc.capnp"),
        schema_dir.join("oneironautics.capnp"),
        schema_dir.join("swarm.capnp"),
    ];

    for schema in &schemas {
        println!("cargo:rerun-if-changed={}", schema.display());
    }

    let mut command = capnpc::CompilerCommand::new();
    command.src_prefix(&schema_dir);
    for schema in &schemas {
        command.file(schema);
    }
    command.run()?;
    Ok(())
}

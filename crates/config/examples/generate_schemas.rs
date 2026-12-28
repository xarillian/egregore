//! Writes the committed schemas and the generated config reference into the checkout given as the only argument.
//! `cargo xtask schemas` runs it.

use std::error::Error;
use std::fs;
use std::path::PathBuf;

use egregore_config::schema::generated_files;

fn main() -> Result<(), Box<dyn Error>> {
    let root = std::env::args_os().nth(1).map(PathBuf::from).ok_or("pass the root of the checkout")?;
    for file in generated_files(&root)? {
        // An unchanged file keeps its modification time, so cargo does not rebuild the tests that embed a schema.
        if fs::read_to_string(&file.path).is_ok_and(|current| current == file.content) {
            continue;
        }
        fs::write(&file.path, file.content).map_err(|err| format!("cannot write {}: {err}", file.path.display()))?;
    }
    Ok(())
}

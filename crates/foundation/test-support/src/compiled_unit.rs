//! A dependency that Cargo has compiled, written without running Cargo.

use std::fs;
use std::io;
use std::path::Path;

/// The name of the unit in Cargo's `target/` directory.
pub const UNIT: &str = "common-0123456789abcdef";

/// A `Cargo.lock` that holds the unit's package.
pub const LOCKFILE: &str = "[[package]]\nname = \"common\"\nversion = \"0.1.0\"\nsource = \"registry\"\n";

const ARTIFACT: &str = "deps/libcommon-0123456789abcdef.rlib";
const COMPILED: &str = "compiled";

/// Writes the unit into `target/debug` of `workspace`, as Cargo leaves it.
///
/// # Errors
///
/// Returns the error from writing a file.
pub fn write_unit(workspace: &Path) -> io::Result<()> {
    let profile = workspace.join("target/debug");
    let fingerprint = profile.join(".fingerprint").join(UNIT);
    fs::create_dir_all(&fingerprint)?;
    fs::create_dir_all(profile.join("deps"))?;
    fs::write(fingerprint.join("lib-common"), "0123456789abcdef")?;
    fs::write(fingerprint.join("lib-common.json"), "{}")?;
    fs::write(profile.join(ARTIFACT), COMPILED)
}

/// Returns whether `target/debug` of `workspace` holds all of the unit.
#[must_use]
pub fn has_unit(workspace: &Path) -> bool {
    let profile = workspace.join("target/debug");
    profile.join(".fingerprint").join(UNIT).join("lib-common").is_file()
        && fs::read_to_string(profile.join(ARTIFACT)).is_ok_and(|artifact| artifact == COMPILED)
}

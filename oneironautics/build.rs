//! Embeds the commit that `--version` prints.

fn main() -> std::io::Result<()> {
    egregore_build_commit::embed()
}

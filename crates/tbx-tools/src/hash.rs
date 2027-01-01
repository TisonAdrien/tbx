use clap::Args;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use tbx_core::{Context, Tool};

#[derive(Args, Debug, Clone)]
pub struct HashArgs {
    /// Files to hash
    #[arg(required = true)]
    pub paths: Vec<PathBuf>,

    /// Hash algorithm (only blake3 supported for now)
    #[arg(long, default_value = "blake3", value_parser = ["blake3"])]
    pub algo: String,

    /// Print only the hash (omit the path)
    #[arg(long)]
    pub no_path: bool,
}

pub struct HashTool {
    pub args: HashArgs,
}

impl Tool for HashTool {
    fn name(&self) -> &'static str {
        "hash"
    }
    fn description(&self) -> &'static str {
        "Compute file hashes (blake3)"
    }

    fn run(&self, ctx: &Context) -> anyhow::Result<()> {
        let pb = if self.args.paths.len() > 1 && !ctx.quiet {
            Some(tbx_core::progress_bar(self.args.paths.len() as u64))
        } else {
            None
        };

        for path in &self.args.paths {
            let hash = hash_file(path)?;
            if ctx.json {
                println!(
                    "{{\"path\":\"{}\",\"hash\":\"{}\",\"algo\":\"{}\"}}",
                    path.display(),
                    hash,
                    self.args.algo
                );
            } else if self.args.no_path {
                println!("{hash}");
            } else {
                println!("{hash}  {}", path.display());
            }
            ctx.detail(&format!("hashed {}", path.display()));
            if let Some(pb) = &pb {
                pb.inc(1);
            }
        }
        if let Some(pb) = &pb {
            pb.finish_and_clear();
        }
        Ok(())
    }
}

fn hash_file(path: &Path) -> anyhow::Result<String> {
    let file = File::open(path)
        .map_err(|e| anyhow::anyhow!("failed to open {}: {e}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_is_deterministic_and_hex_encoded() {
        let mut tmp = std::env::temp_dir();
        tmp.push(format!("tbx-test-hash-{}.txt", std::process::id()));
        std::fs::write(&tmp, b"hello world").unwrap();

        let h1 = hash_file(&tmp).unwrap();
        let h2 = hash_file(&tmp).unwrap();
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 64, "blake3 hex output must be 64 chars");

        std::fs::remove_file(&tmp).ok();
    }
}

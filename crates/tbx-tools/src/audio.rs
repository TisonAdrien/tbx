use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use clap::{Args, Subcommand, ValueEnum};
use tbx_core::{json_error, json_ok, Context, Tool};

static TEMP_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Subcommand, Debug)]
pub enum AudioCmd {
    /// Transcribe audio locally with Whisper
    #[command(long_about = "Transcribe an audio file locally with Whisper.\n\n\
        Examples:\n  \
        tbx audio transcribe --model ~/models/ggml-base.bin talk.mp3\n  \
        tbx audio transcribe --model base --engine whisper talk.mp3\n  \
        tbx audio transcribe --model ~/models/ggml-base.bin --output talk.txt --apply talk.mp3\n  \
        tbx audio transcribe --model ~/models/ggml-base.bin --json talk.mp3\n\n\
        Default engine is auto: a binary named whisper-cli/whisper-cpp uses \
        whisper.cpp arguments, a binary named whisper uses OpenAI Whisper CLI \
        arguments. Override with --engine. Set --whisper-bin or TBX_WHISPER_BIN.\n\
        Without --output, the transcript is printed to stdout. With --output FILE, \
        --apply is required to write it; preview only otherwise. The global \
        --dry-run flag always wins and prevents running Whisper.\n\
        This tool does not download models. With whisper.cpp, --model is a path \
        to a ggml .bin file; with OpenAI Whisper, --model is a model name.")]
    Transcribe(AudioTranscribeArgs),
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhisperEngine {
    Auto,
    WhisperCli,
    Whisper,
}

#[derive(Args, Debug, Clone)]
pub struct AudioTranscribeArgs {
    /// Audio file to transcribe
    #[arg(value_name = "AUDIO")]
    pub input: PathBuf,

    /// Model path (whisper.cpp .bin) or model name (OpenAI Whisper)
    #[arg(long, env = "TBX_WHISPER_MODEL", value_name = "MODEL")]
    pub model: String,

    /// Whisper binary (default: whisper-cli; override with TBX_WHISPER_BIN)
    #[arg(
        long,
        env = "TBX_WHISPER_BIN",
        default_value = "whisper-cli",
        value_name = "BIN"
    )]
    pub whisper_bin: String,

    /// Whisper engine
    #[arg(long, value_enum, default_value_t = WhisperEngine::Auto)]
    pub engine: WhisperEngine,

    /// Spoken language code, or auto
    #[arg(long, default_value = "auto", value_name = "LANG")]
    pub language: String,

    /// Number of threads for whisper.cpp
    #[arg(long, value_name = "N")]
    pub threads: Option<usize>,

    /// Write the transcript to this file (requires --apply)
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Overwrite the output file if it exists
    #[arg(long)]
    pub overwrite: bool,

    /// Actually write --output (otherwise preview only)
    #[arg(long)]
    pub apply: bool,
}

pub struct AudioTool {
    pub cmd: AudioCmd,
}

impl Tool for AudioTool {
    fn name(&self) -> &'static str {
        "audio"
    }

    fn description(&self) -> &'static str {
        "Audio tools"
    }

    fn run(&self, ctx: &Context) -> anyhow::Result<()> {
        match &self.cmd {
            AudioCmd::Transcribe(args) => transcribe(args, ctx),
        }
    }
}

fn transcribe(args: &AudioTranscribeArgs, ctx: &Context) -> anyhow::Result<()> {
    if let Some(output) = &args.output {
        if output.exists() && !args.overwrite {
            anyhow::bail!(
                "{} already exists (use --overwrite to replace it)",
                output.display()
            );
        }
    }
    if args.model.trim().is_empty() {
        anyhow::bail!("--model cannot be empty");
    }
    if args.threads == Some(0) {
        anyhow::bail!("--threads must be at least 1");
    }

    let should_write = args.output.is_some() && args.apply && !ctx.dry_run;
    let engine = effective_engine(args.engine, &args.whisper_bin);
    if ctx.dry_run || (args.output.is_some() && !args.apply) {
        if args.output.is_some() && args.apply && ctx.dry_run && !ctx.quiet {
            ctx.say("--apply is ignored because --dry-run is active; nothing will be written.");
        }
        if ctx.json {
            let mut value = serde_json::json!({
                "source": args.input.to_string_lossy(),
                "status": "planned",
                "language": args.language,
                "engine": engine.as_str(),
            });
            if let Some(output) = &args.output {
                value["output"] = serde_json::json!(output.to_string_lossy());
            }
            json_ok(&value);
        } else if let Some(output) = &args.output {
            ctx.say(&format!(
                "[planned] transcribe {} -> {}",
                args.input.display(),
                output.display()
            ));
            ctx.say("Preview only: no file was written. Use --apply to write the transcript.");
        } else {
            ctx.say(&format!(
                "[planned] transcribe {} (no output file)",
                args.input.display()
            ));
        }
        return Ok(());
    }

    let transcript = match run_whisper(args, engine) {
        Ok(text) => text,
        Err(error) => {
            if ctx.json {
                json_error(
                    &serde_json::json!({
                        "source": args.input.to_string_lossy(),
                        "status": "error",
                        "error": error.to_string(),
                    }),
                    &error.to_string(),
                );
            }
            return Err(error);
        }
    };

    if should_write {
        let output = args.output.as_ref().expect("checked above");
        if let Some(parent) = output.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|error| {
                    anyhow::anyhow!("failed to create {}: {error}", parent.display())
                })?;
            }
        }
        fs::write(output, format!("{transcript}\n"))
            .map_err(|error| anyhow::anyhow!("failed to write {}: {error}", output.display()))?;
    }

    if ctx.json {
        let mut value = serde_json::json!({
            "source": args.input.to_string_lossy(),
            "status": if should_write { "written" } else { "transcribed" },
            "language": args.language,
            "engine": engine.as_str(),
            "text": transcript,
        });
        if let Some(output) = &args.output {
            value["output"] = serde_json::json!(output.to_string_lossy());
        }
        json_ok(&value);
    } else if should_write {
        let output = args.output.as_ref().expect("checked above");
        ctx.say(&format!(
            "Wrote transcript to {} ({} chars).",
            output.display(),
            transcript.chars().count()
        ));
    } else {
        ctx.say(&transcript);
    }
    Ok(())
}

fn run_whisper(args: &AudioTranscribeArgs, engine: WhisperEngine) -> anyhow::Result<String> {
    let temp = std::env::temp_dir().join(format!(
        "tbx-whisper-{}-{}",
        std::process::id(),
        TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&temp)
        .map_err(|error| anyhow::anyhow!("failed to create temp dir: {error}"))?;
    let result = (|| {
        let (command_args, transcript_path) = whisper_command(args, engine, &temp);
        let output = Command::new(&args.whisper_bin)
            .args(&command_args)
            .output()
            .map_err(|error| {
                anyhow::anyhow!(
                    "failed to run {} (is Whisper installed and on PATH?): {error}",
                    args.whisper_bin
                )
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let message = if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            };
            anyhow::bail!("whisper failed ({}): {message}", output.status);
        }
        fs::read_to_string(&transcript_path)
            .map(|text| text.trim_end().to_string())
            .map_err(|error| {
                anyhow::anyhow!(
                    "whisper did not produce {}: {error}",
                    transcript_path.display()
                )
            })
    })();
    let _ = fs::remove_dir_all(&temp);
    result
}

fn whisper_command(
    args: &AudioTranscribeArgs,
    engine: WhisperEngine,
    temp: &Path,
) -> (Vec<String>, PathBuf) {
    match engine {
        WhisperEngine::Whisper => {
            let base = args
                .input
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| "transcript".to_string());
            let mut command_args = vec![
                args.input.to_string_lossy().into_owned(),
                "--model".to_string(),
                args.model.clone(),
                "--output_format".to_string(),
                "txt".to_string(),
                "--output_dir".to_string(),
                temp.to_string_lossy().into_owned(),
            ];
            if args.language != "auto" {
                command_args.push("--language".to_string());
                command_args.push(args.language.clone());
            }
            (command_args, temp.join(format!("{base}.txt")))
        }
        WhisperEngine::WhisperCli | WhisperEngine::Auto => {
            let base = temp.join("transcript");
            let mut command_args = vec![
                "-m".to_string(),
                args.model.clone(),
                "-f".to_string(),
                args.input.to_string_lossy().into_owned(),
                "-otxt".to_string(),
                "-of".to_string(),
                base.to_string_lossy().into_owned(),
            ];
            if args.language != "auto" {
                command_args.push("-l".to_string());
                command_args.push(args.language.clone());
            }
            if let Some(threads) = args.threads {
                command_args.push("-t".to_string());
                command_args.push(threads.to_string());
            }
            (command_args, base.with_extension("txt"))
        }
    }
}

fn effective_engine(engine: WhisperEngine, binary: &str) -> WhisperEngine {
    if engine != WhisperEngine::Auto {
        return engine;
    }
    let name = Path::new(binary)
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if name.contains("whisper-cli") || name.contains("whisper-cpp") {
        WhisperEngine::WhisperCli
    } else if name == "whisper" || name == "whisper.exe" {
        WhisperEngine::Whisper
    } else {
        WhisperEngine::WhisperCli
    }
}

impl WhisperEngine {
    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::WhisperCli => "whisper-cli",
            Self::Whisper => "whisper",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::test_support::{test_ctx, tmpdir};

    #[cfg(unix)]
    fn args_with_output(dir: &Path, output: PathBuf, apply: bool) -> AudioTranscribeArgs {
        let input = dir.join("talk.wav");
        fs::write(&input, b"fake audio").unwrap();
        let model = dir.join("model.bin");
        fs::write(&model, b"fake model").unwrap();
        let bin = dir.join("fake-whisper");
        fs::write(
            &bin,
            "#!/bin/sh\nout=''\nwhile [ \"$#\" -gt 0 ]; do\n  case \"$1\" in\n    -of) shift; out=\"$1\";;\n  esac\n  shift\ndone\nprintf 'Hello from whisper\\n' > \"$out.txt\"\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(&bin).unwrap().permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&bin, permissions).unwrap();
        }
        AudioTranscribeArgs {
            input,
            model: model.to_string_lossy().into_owned(),
            whisper_bin: bin.to_string_lossy().into_owned(),
            engine: WhisperEngine::WhisperCli,
            language: "auto".to_string(),
            threads: None,
            output: Some(output),
            overwrite: false,
            apply,
        }
    }

    #[cfg(unix)]
    #[test]
    fn transcribes_with_a_fake_whisper_cli() {
        let dir = tmpdir("audio-transcribe");
        let output = dir.join("transcript.txt");
        let args = args_with_output(&dir, output.clone(), true);
        AudioTool {
            cmd: AudioCmd::Transcribe(args),
        }
        .run(&test_ctx())
        .unwrap();
        assert_eq!(fs::read_to_string(&output).unwrap(), "Hello from whisper\n");
    }

    #[cfg(unix)]
    #[test]
    fn preview_does_not_run_or_write() {
        let dir = tmpdir("audio-preview");
        let output = dir.join("transcript.txt");
        let args = args_with_output(&dir, output.clone(), false);
        AudioTool {
            cmd: AudioCmd::Transcribe(args),
        }
        .run(&test_ctx())
        .unwrap();
        assert!(!output.exists());
    }

    #[test]
    fn whisper_cli_arguments_include_model_input_and_language() {
        let args = AudioTranscribeArgs {
            input: PathBuf::from("talk.wav"),
            model: "model.bin".to_string(),
            whisper_bin: "whisper-cli".to_string(),
            engine: WhisperEngine::WhisperCli,
            language: "fr".to_string(),
            threads: Some(4),
            output: None,
            overwrite: false,
            apply: false,
        };
        let (command_args, path) =
            whisper_command(&args, WhisperEngine::WhisperCli, Path::new("/tmp"));
        assert!(command_args.contains(&"-m".to_string()));
        assert!(command_args.contains(&"model.bin".to_string()));
        assert!(command_args.contains(&"talk.wav".to_string()));
        assert!(command_args.contains(&"fr".to_string()));
        assert!(command_args.contains(&"4".to_string()));
        assert_eq!(path, PathBuf::from("/tmp").join("transcript.txt"));
    }

    #[test]
    fn auto_detects_whisper_cli_and_openai_names() {
        assert_eq!(
            effective_engine(WhisperEngine::Auto, "/usr/local/bin/whisper-cli"),
            WhisperEngine::WhisperCli
        );
        assert_eq!(
            effective_engine(WhisperEngine::Auto, "/usr/local/bin/whisper"),
            WhisperEngine::Whisper
        );
    }
}

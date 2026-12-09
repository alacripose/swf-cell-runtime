//! The `swf-cell-runtime` command.
//!
//!     swf-cell-runtime selftest
//!     swf-cell-runtime info <file.swf>
//!     swf-cell-runtime play <file.swf> [--out <dir>] [--frames <n>] [--report <path>]
//!     swf-cell-runtime play --synthetic [--out <dir>] [--report <path>]
//!     swf-cell-runtime write-synthetic <path.swf> [--compressed]
//!
//! A refusal exits 2 and carries its code, because a caller that only sees a
//! non-zero status cannot tell a corrupt file from a file this renderer simply
//! does not read.

use std::path::PathBuf;
use std::process::ExitCode;
use swf_cell_runtime::{selftest, sha256, synthetic};

fn usage() -> String {
    [
        "swf-cell-runtime selftest",
        "swf-cell-runtime info <file.swf>",
        "swf-cell-runtime play <file.swf> [--out <dir>] [--frames <n>] [--report <path>]",
        "swf-cell-runtime play --synthetic [--out <dir>] [--report <path>]",
        "swf-cell-runtime write-synthetic <path.swf> [--compressed]",
    ]
    .join("\n")
}

fn value_after(arguments: &[String], flag: &str) -> Option<String> {
    let position = arguments.iter().position(|argument| argument == flag)?;
    arguments.get(position + 1).cloned()
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();

    match arguments.first().map(String::as_str) {
        Some("selftest") => {
            let rows = selftest::rows();
            for row in &rows {
                println!(
                    "{:<9} {:<46} {}",
                    if row.held { "held" } else { "REFUSED" },
                    row.check,
                    row.detail
                );
            }
            let refused = rows.iter().filter(|row| !row.held).count();
            let held = rows.len() - refused;
            println!(
                "\n{held}/{} held{}",
                rows.len(),
                if refused == 0 {
                    String::new()
                } else {
                    format!(", {refused} refused")
                }
            );
            if refused == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            }
        }
        Some("info") => {
            let Some(path) = arguments.get(1) else {
                eprintln!("refused info-needs-a-path\n{}", usage());
                return ExitCode::from(2);
            };
            let bytes = match std::fs::read(path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    eprintln!("refused file-unreadable: {path}: {error}");
                    return ExitCode::from(2);
                }
            };
            match swf_cell_runtime::info(&bytes) {
                Ok(summary) => {
                    println!("{summary}");
                    println!("{}", sha256::receipt_bytes(&bytes));
                    ExitCode::SUCCESS
                }
                Err(refusal) => {
                    eprintln!("refused {refusal}");
                    ExitCode::from(2)
                }
            }
        }
        Some("play") => {
            let generated = arguments.iter().any(|argument| argument == "--synthetic");

            let bytes = if generated {
                let bytes = synthetic::playable();
                println!(
                    "playing the synthetic movie, {} bytes, {}",
                    bytes.len(),
                    sha256::receipt_bytes(&bytes)
                );
                bytes
            } else {
                let Some(path) = arguments.get(1) else {
                    eprintln!("refused play-needs-a-path-or---synthetic\n{}", usage());
                    return ExitCode::from(2);
                };
                match std::fs::read(path) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        eprintln!("refused file-unreadable: {path}: {error}");
                        return ExitCode::from(2);
                    }
                }
            };

            let output = value_after(&arguments, "--out")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("frames"));
            let frames = value_after(&arguments, "--frames").and_then(|value| value.parse().ok());

            match swf_cell_runtime::play(&bytes, &output, frames) {
                Ok(played) => {
                    println!("{} frame(s) written to {}", played.frames, output.display());
                    for (index, digest) in played.digests.iter().enumerate() {
                        let report = &played.reports[index];
                        println!(
                            "  frame {index}: {} shape(s), {} loop(s) painted, {} not painted, {} pixel(s)  {digest}",
                            report.shapes_painted,
                            report.loops_painted,
                            report.loops_unpainted,
                            report.pixels
                        );
                    }
                    if played.missing_characters > 0 {
                        println!(
                            "  {} placement(s) named a character the file does not define",
                            played.missing_characters
                        );
                    }
                    println!(
                        "  nvbridge: {} {}",
                        swf_cell_runtime::nvbridge::JOIN,
                        swf_cell_runtime::nvbridge::state_name(
                            &swf_cell_runtime::nvbridge::measured()
                        )
                    );

                    if let Some(path) = value_after(&arguments, "--report") {
                        match std::fs::write(&path, &played.report) {
                            Ok(()) => println!(
                                "  report {path} {}",
                                sha256::receipt_bytes(played.report.as_bytes())
                            ),
                            Err(error) => {
                                eprintln!("refused report-unwritable: {path}: {error}")
                            }
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(refusal) => {
                    eprintln!("refused {refusal}");
                    ExitCode::from(2)
                }
            }
        }
        Some("write-synthetic") => {
            let Some(path) = arguments.get(1) else {
                eprintln!("refused write-synthetic-needs-a-path\n{}", usage());
                return ExitCode::from(2);
            };
            let compressed = arguments.iter().any(|argument| argument == "--compressed");
            let bytes = if compressed {
                synthetic::compress(&synthetic::playable(), true)
            } else {
                synthetic::playable()
            };
            match std::fs::write(path, &bytes) {
                Ok(()) => {
                    println!(
                        "wrote {path}, {} bytes, {}{}",
                        bytes.len(),
                        sha256::receipt_bytes(&bytes),
                        if compressed { ", CWS" } else { ", FWS" }
                    );
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("refused file-unwritable: {path}: {error}");
                    ExitCode::from(2)
                }
            }
        }
        Some(other) => {
            eprintln!("refused command-unknown: {other}\n{}", usage());
            ExitCode::from(2)
        }
        None => {
            eprintln!("{}", usage());
            ExitCode::from(2)
        }
    }
}

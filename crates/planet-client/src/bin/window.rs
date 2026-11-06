//! The wgpu client format: a window over a mounted package, driven by the package's cadence.
//!
//! **Where the package is comes from a resolution, not from the working directory.** `--root` wins,
//! then `PLANET_ROOT`, then the executable's own tree, then the working directory (`root::resolve`),
//! and the run prints the root, the package and the counts it used. A run started from another
//! directory therefore reports the package it actually read instead of "no package in generated/".
//!
//! **A dropped `.swf` is imported and played.** The window runs the `swf-import` binary that sits
//! beside it into `generated/<id>/`, then mounts that package and replaces the whole movie — scene,
//! carried frames, rate, programs and score. A drop of anything else, or an import that fails, is
//! refused by name and the movie that was playing keeps playing.
//!
//! Nothing here parses a frame, a surface or a package, and nothing here pairs a window with a frame:
//! the mount did that. The one thing this file reads out of a frame is the artifact table's lowered
//! programs, because a program is the package's own bytes carried for the code lane.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use planet_client::input::Router;
use planet_client::palette::{Palette, Rgba};
use planet_client::playback::Score;
use planet_client::render::{self, FrameBatch, FramePlan, Loaded, Scene};
use planet_client::{batch, draw, font, picture, root, scene, texel, CellMount, Timeline};
use planet_package::program::Program;

/// The newest file with `extension` directly inside `dir`.
fn newest(dir: &Path, extension: &str) -> Option<PathBuf> {
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        if path.extension().and_then(|e| e.to_str()) != Some(extension) {
            continue;
        }
        let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
        let better = match &best {
            None => true,
            Some((when, name)) => (modified, &path) > (*when, name),
        };
        if better {
            best = Some((modified, path));
        }
    }
    best.map(|(_, path)| path)
}

/// **Every package a run may start from**: one directly in `generated/`, or one in an import's own
/// directory beneath it (`generated/<id>/<id>.pkg`). Each import writes its own directory, so two
/// dropped movies never mix their `.frame` documents.
fn packages_under(root: &Path) -> Vec<PathBuf> {
    let generated = root.join("generated");
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    let Ok(entries) = std::fs::read_dir(&generated) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(package) = newest(&path, "pkg") {
                if let Ok(modified) = std::fs::metadata(&package).and_then(|meta| meta.modified()) {
                    found.push((modified, package));
                }
            }
        } else if path.extension().and_then(|e| e.to_str()) == Some("pkg") {
            if let Ok(modified) = std::fs::metadata(&path).and_then(|meta| meta.modified()) {
                found.push((modified, path));
            }
        }
    }
    // **Name order, not mtime.** The series plays in its own numbering, so a freshly imported or
    // touched package cannot jump in front of `swf1`; the entry point is the first name.
    found.sort_by(|left, right| left.1.cmp(&right.1));
    found.into_iter().map(|(_, path)| path).collect()
}

/// **The series entry.** A run opens `swf1`: the bloon imports name their movies `swf1`..`swf4`, and
/// the first of them is the entry point. A tree with no `swf1` opens the first `swf*` package, and a
/// tree with neither falls back to the first package by name. Selection reads the package's own id,
/// never the file system's clock and never which import happened to finish last.
fn first_package(root: &Path) -> Option<PathBuf> {
    let packages = packages_under(root);
    let id = |path: &PathBuf| {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    packages
        .iter()
        .find(|path| id(path) == "swf1")
        .or_else(|| packages.iter().find(|path| id(path).starts_with("swf")))
        .or_else(|| packages.first())
        .cloned()
}

/// Every frame document beside the package, in file-name order. The package's own directory is the
/// scope: an import's frames live with its package, never in a directory shared with another movie.
fn frame_documents(dir: &Path) -> Vec<String> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("frame"))
        .collect();
    paths.sort();
    paths
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .collect()
}

/// The movie's declared rate, read from the surface's own `frames at N fps` row - the number the
/// importer took from the SWF header. The scene's own lines cannot answer this: its fill lines read
/// `paper fill-0 at (0, 0) for 80 cells`, so a scan for " at " finds `(0,` and no rate, which is why
/// every run used to start at zero and never leave the first frame. A surface that states no rate
/// answers zero, which `Timeline` treats as undeclared rather than as a cadence to invent.
fn declared_fps(surface: &planet_package::surface::Surface) -> f32 {
    for window in &surface.windows {
        for node in &window.nodes {
            if let Some(position) = node.value.find(" frames at ") {
                let rest = &node.value[position + " frames at ".len()..];
                if let Some(number) = rest.split_whitespace().next() {
                    if let Ok(fps) = number.parse::<f32>() {
                        return fps;
                    }
                }
            }
        }
    }
    0.0
}

/// **The programs a package carries**, read out of the artifact table where the importer lowered the
/// movie's action records. A program that does not parse is named with its path and the reader's code;
/// it is not replaced by a guessed behaviour.
fn programs_of(carried: &[planet_package::CellFrame]) -> (Vec<Program>, Vec<String>) {
    let mut programs = Vec::new();
    let mut refusals = Vec::new();
    for frame in carried {
        for artifact in &frame.artifacts {
            let path = artifact.path.as_str();
            if !path.starts_with("script/program-") || !path.ends_with(".txt") {
                continue;
            }
            let text = match std::str::from_utf8(&artifact.bytes) {
                Ok(text) => text,
                Err(error) => {
                    refusals.push(format!(
                        "{path}: program-encoding — not UTF-8 at byte {}",
                        error.valid_up_to()
                    ));
                    continue;
                }
            };
            match Program::parse(text) {
                Ok(program) => programs.push(program),
                Err(refusal) => refusals.push(format!(
                    "{path}: {} — {}",
                    refusal.code(),
                    refusal.message()
                )),
            }
        }
    }
    (programs, refusals)
}

fn empty(title: String, lines: Vec<String>) -> Loaded {
    Loaded {
        scene: Scene::new(title, lines),
        quads: Vec::new(),
        carried: Vec::new(),
        plan: None,
        fps: 0.0,
        programs: Vec::new(),
        router: None,
        score: None,
    }
}

/// **Load one movie**: the package named, or the newest one under the resolved root. Every refusal is
/// stated in the scene and on stderr, and the run says which root and which package it used even when
/// it found nothing.
fn opened(root: &Path, package: Option<PathBuf>) -> Loaded {
    let generated = root.join("generated");
    let path = match package.or_else(|| first_package(root)) {
        Some(path) => path,
        None => {
            return empty(
                format!("no package under {}", generated.display()),
                vec![
                    format!("root {} (resolved)", root.display()),
                    format!(
                        "run the importer: swf-import <input.swf> generated/<id>/<id>.pkg generated/<id>/mount-ledger.tsv <id>"
                    ),
                    format!("or drop a .swf file on this window"),
                ],
            )
        }
    };
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => {
            return empty(
                format!("package unreadable: {}", path.display()),
                vec![format!("root {}", root.display()), error.to_string()],
            )
        }
    };
    let dir = path.parent().unwrap_or(root).to_path_buf();
    let documents = frame_documents(&dir);
    let views: Vec<&str> = documents.iter().map(String::as_str).collect();
    let mut mount = CellMount::new();
    // **The payloads the frame documents name live beside the package**, under `<stem>.artifacts`;
    // the importer wrote each one there and the rows carry the digests the reader checks.
    let origin = path.with_extension("artifacts");
    let adopted = match mount.adopt_frames_in(&bytes, &views, Some(&origin), 0) {
        Ok(adopted) => adopted,
        Err(refusals) => {
            return empty(
                format!("refused {}", refusals.code()),
                vec![
                    format!("root {}", root.display()),
                    format!("package {}", path.display()),
                    refusals.message(),
                ],
            )
        }
    };
    let router = Router::new(&adopted.surface);
    let mut shown = scene::from_adopted(adopted);
    let fps = declared_fps(&adopted.surface);
    let timeline = Timeline::of(adopted, "stage").at_rate(fps);
    eprintln!(
        "root {} package {} timeline {} frames at {fps} fps ({} rate units, fixed point), {} ns a frame",
        root.display(),
        path.display(),
        timeline.len(),
        timeline.frame_rate().units_value(),
        timeline.frame_nanos().unwrap_or(0)
    );

    let carried: Vec<planet_package::CellFrame> = timeline
        .frames()
        .iter()
        .map(|frame| (*frame).clone())
        .collect();

    // **The code lane's input is the package's own lowered programs.** Each artifact is a cell
    // program the importer wrote from one action record; the driver runs them in package order.
    let (programs, program_refusals) = programs_of(&carried);
    for refusal in &program_refusals {
        eprintln!("program refused {refusal}");
    }
    let operations: usize = programs.iter().map(|program| program.ops.len()).sum();
    if programs.is_empty() {
        eprintln!(
            "script none: the package carries no lowered program, so every tick is the clock's"
        );
    } else {
        eprintln!(
            "script {} programs, {operations} operations: {}",
            programs.len(),
            programs
                .iter()
                .map(|program| program.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    let score = Score::prepare(carried.iter());
    eprintln!(
        "score {} clips across {} frames, {} unreadable; a frame starts its sounds on the tick that shows it; device {}",
        score.clip_total(),
        carried.len(),
        score.unreadable_total(),
        Score::DEVICE
    );

    // The run's identity, stated on the scene itself so a window opened from any directory reports
    // the same facts a run printed.
    shown.lines.push(format!("root {}", root.display()));
    shown.lines.push(format!("package {}", path.display()));
    shown.lines.push(format!("frames {} carried", carried.len()));
    shown.lines.push(if programs.is_empty() {
        "programs none lowered".to_string()
    } else {
        format!(
            "programs {} lowered, {operations} operations",
            programs.len()
        )
    });
    shown.lines.push("drop a .swf file here to import and play it".to_string());

    // The first frame is drawn once for the report.
    let displayed = Palette::declared();
    if let Some(frame) = timeline.frames().first() {
        match draw::raster_of("stage", frame, 1, &displayed) {
            Ok(raster) => {
                shown.lines.push(format!(
                    "raster {} by {} cells from {}",
                    raster.raster.cols, raster.raster.rows, raster.frame
                ));
                let painted: Vec<&planet_client::Cell> = raster
                    .raster
                    .cells
                    .iter()
                    .filter(|cell| cell.paper != Rgba::TRANSPARENT)
                    .collect();
                eprintln!("drawn {} cells in {}", painted.len(), raster.frame);
                match (picture::paint(&raster), batch::plan(&raster)) {
                    (Ok(picture), Ok(planned)) => {
                        shown.lines.push(format!(
                            "picture {} by {} {} (stride {})",
                            picture.width,
                            picture.height,
                            picture::Picture::FORMAT,
                            picture.stride
                        ));
                        shown.lines.push(format!(
                            "batch {} quads for {}",
                            planned.quads.len(),
                            raster.frame
                        ));
                    }
                    (Err(refusals), _) | (_, Err(refusals)) => shown.lines.push(format!(
                        "not painted: {} — {}",
                        refusals.code(),
                        refusals.message()
                    )),
                }
            }
            Err(refusals) => shown.lines.push(format!(
                "not drawn: {} — {}",
                refusals.code(),
                refusals.message()
            )),
        }
    }

    let plan: FramePlan = Box::new(move |frame: &planet_package::CellFrame| {
        // **Art is never approximated by cells.** Where the package states content or animation it
        // does not carry, the plan refuses by name and paints nothing.
        planet_client::approximation::refuse(frame)
            .map_err(|refused| format!("{} {}", refused.code, refused.message))?;
        let palette = Palette::declared();
        let raster = draw::raster_of("stage", frame, 1, &palette)
            .map_err(|refusals| format!("{} {}", refusals.code(), refusals.message()))?;
        let mut image = picture::paint(&raster)
            .map_err(|refusals| format!("{} {}", refusals.code(), refusals.message()))?;
        // **The frame's bitmaps are textures, not baked pixels.** A `texel` row names the carried
        // block and its rectangle; the block travels to the GPU as a layer and the rectangle becomes
        // one textured quad, so nothing copies the bitmap through the picture first.
        let bitmaps = texel::texels_in(frame);
        let sprites = batch::sprites(frame, &bitmaps, font::CELL_W, font::CELL_H);
        Ok(FrameBatch {
            id: frame.id.clone(),
            quads: batch::from_picture(&image),
            sprites,
            bitmaps,
        })
    });
    Loaded {
        scene: shown,
        quads: Vec::new(),
        carried,
        plan: Some(plan),
        fps,
        programs,
        router: Some(router),
        score: Some(score),
    }
}

/// One id a package and a directory may carry: lower-case, digits and single hyphens.
fn identifier(text: &str) -> String {
    let mut id = String::new();
    for character in text.chars() {
        let character = character.to_ascii_lowercase();
        if character.is_ascii_alphanumeric() {
            id.push(character);
        } else if !id.ends_with('-') {
            id.push('-');
        }
    }
    let id = id.trim_matches('-').to_string();
    if id.is_empty() {
        "dropped".to_string()
    } else {
        id
    }
}

/// The importer this build ships, beside the window. Absent is a refusal with a name, never a guess at
/// a path or a second importer.
fn importer_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let name = if cfg!(windows) {
        "swf-import.exe"
    } else {
        "swf-import"
    };
    let path = dir.join(name);
    path.is_file().then_some(path)
}

/// **A dropped file, imported and loaded.** The drop is refused by name when it is not a `.swf`, when
/// the importer is missing, or when the import exits non-zero; in every refusal the movie that was
/// playing is left untouched by the caller.
fn drop_handler(root: PathBuf) -> Box<dyn Fn(&Path) -> Result<Loaded, String>> {
    Box::new(move |path: &Path| {
        let is_swf = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| extension.eq_ignore_ascii_case("swf"))
            .unwrap_or(false);
        if !is_swf {
            return Err(format!("drop-not-swf: {} is not a .swf file", path.display()));
        }
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("dropped");
        let id = identifier(stem);
        let out = root.join("generated").join(&id);
        std::fs::create_dir_all(&out)
            .map_err(|error| format!("generated-unwritable: {} — {error}", out.display()))?;
        let package = out.join(format!("{id}.pkg"));
        let ledger = out.join("mount-ledger.tsv");
        let importer = importer_path()
            .ok_or_else(|| "importer-absent: no swf-import beside this binary".to_string())?;
        eprintln!(
            "import {} -> {} via {}",
            path.display(),
            package.display(),
            importer.display()
        );
        let output = std::process::Command::new(&importer)
            .arg(path)
            .arg(&package)
            .arg(&ledger)
            .arg(&id)
            .output()
            .map_err(|error| format!("importer-failed: {} — {error}", importer.display()))?;
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            eprintln!("import {line}");
        }
        for line in String::from_utf8_lossy(&output.stderr).lines() {
            eprintln!("import! {line}");
        }
        if !output.status.success() {
            return Err(format!("import-failed: exit {:?}", output.status.code()));
        }
        if !package.is_file() {
            return Err(format!(
                "import-failed: no package at {}",
                package.display()
            ));
        }
        eprintln!("import wrote {}", package.display());
        Ok(opened(&root, Some(package)))
    })
}

fn arguments() -> Result<(PathBuf, Option<PathBuf>), Box<dyn std::error::Error>> {
    let mut explicit: Option<PathBuf> = None;
    let mut package: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => {
                explicit = Some(PathBuf::from(
                    args.next().ok_or("--root needs a directory")?,
                ));
            }
            "--package" => {
                package = Some(PathBuf::from(
                    args.next().ok_or("--package needs a file")?,
                ));
            }
            "-h" | "--help" => {
                println!(
                    "usage: window [--root <dir>] [--package <file>]\n\n\
                     reads the newest .pkg under <root>/generated (or an import directory beneath\n\
                     it), mounts its .frame documents, executes its lowered programs and plays its\n\
                     cadence. A dropped .swf is imported into <root>/generated/<id>/ and played."
                );
                std::process::exit(0);
            }
            other => {
                return Err(format!(
                    "unknown argument {other:?}; usage: window [--root <dir>] [--package <file>]"
                )
                .into())
            }
        }
    }
    let cwd = std::env::current_dir()?;
    let exe = std::env::current_exe().ok();
    let env_root = std::env::var_os("PLANET_ROOT").map(PathBuf::from);
    let root = root::resolve(explicit.as_deref(), env_root.as_deref(), exe.as_deref(), &cwd);
    Ok((root, package))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // **The debug console comes first, and its absence is a refusal.** A game window whose debug
    // output has nowhere to appear is refused, not opened: the console is part of the client, and
    // dropping it is the one change the gate below refuses.
    let _console = planet_client::console::DebugConsole::require()?;
    let (root, package) = arguments()?;
    let loaded = opened(&root, package);
    eprintln!(
        "window root {} (from {}, package {}); drop a .swf to import and play it",
        root.display(),
        if root == std::env::current_dir().unwrap_or_default() {
            "the working directory"
        } else {
            "--root, PLANET_ROOT or the executable's tree"
        },
        loaded.scene.title
    );
    render::run_with_drops(loaded, drop_handler(root))
}

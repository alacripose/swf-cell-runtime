//! `swf-cell-runtime`: play an SWF file.
//!
//! The new renderer for the `swf-cell-runtime` family project, written to the
//! orchestration devkit's shape: one Rust binary, its own gate, a named refusal
//! for everything it cannot do, and a receipt for everything it can.
//!
//! ## Playability first
//!
//! The order of work is deliberate. An SWF renderer that parses every tag and
//! draws none is a validator. So the first thing that works end to end is a
//! file that opens, a display list that stages, a rasterizer that paints and a
//! PNG a person can look at. Everything else is declared against that.
//!
//! ## Ruffle as the example
//!
//! Ruffle is the reference: an `swf` parser, a `core` runtime and a render
//! backend that takes a triangle list. This crate is the same three parts at the
//! size of one session's work, with the render backend split into the cell
//! rasterizer that always runs and the devkit's `nvbridge` path that refuses
//! by name.
//!
//! ## The gates
//!
//! | gate | question | state |
//! |---|---|---|
//! | parse | does the file open, `FWS` or `CWS` | held |
//! | stage | do the tags become frames | held |
//! | paint | does the cell rasterizer paint them | held |
//! | gpu | does the Shokado module draw them on nvbridge | measured in `reports/shokado-nvbridge.json` |
//!
//! The GPU path is Shokado's: `shaders/fill.bento` is compiled by `bto-c
//! --gen=spirv` to the two modules beside it, and `probes/nvbridge_fill.c`
//! draws the tessellated fill with them on the D3D12 adapter. The cell
//! rasterizer is the fallback, and the state is read from that run's receipt
//! rather than from a constant in either project.

pub mod action;
/// The family's AVM1 runtime, vendored byte for byte from `testport1/crates/avm1`.
///
/// **This is a vendored module, not a reimplementation.** The renderer's own `script` module was a bounded stack
/// machine that refused `call-function` and every object operation, so it could not run a game's loader even when it
/// read the records correctly. `testport1/crates/avm1` is a real AVM1: values, scope chain, interpreter, function
/// calls, and an event loop. Measured before vendoring: it lowers and executes all 37 of swf1's action records (777
/// instructions) with zero refusals.
///
/// It is vendored rather than depended on because it is std-only (its declared `swf-import` dependency is never used
/// in `lib.rs`) and this crate is deliberately zero-dependency. The source digest is recorded in
/// `reports/avm1-audit.json`; a vendored copy that drifts from that digest is a defect, not an upgrade.
///
/// Writing a second interpreter here would have been the third implementation of one thing, which the family rule
/// against a second implementation forbids and which I was about to commit.
pub mod avm1;
pub mod bitmap;
pub mod display;
pub mod geom;
pub mod inflate;
pub mod json;
pub mod nvbridge;
pub mod png;
pub mod player;
pub mod stage;
pub mod stage_live;
pub mod raster;
pub mod script;
pub mod reader;
pub mod selftest;
pub mod shader;
pub mod shape;
pub mod sha256;
pub mod swf;
pub mod synthetic;
pub mod tessellate;
pub mod text;

use geom::Rect;
use std::path::{Path, PathBuf};

/// What `play` did, which is what a receipt records.
pub struct Played {
    pub frames: usize,
    pub pngs: Vec<PathBuf>,
    pub digests: Vec<String>,
    pub reports: Vec<display::PaintReport>,
    pub missing_characters: usize,
    /// How many action instructions the movie's records ran.
    pub executed: usize,
    /// How many records refused, by name.
    pub refusals: usize,
    /// How many times the movie's own records sent the playhead back, which is a title menu loop.
    pub playhead_loops: usize,
    /// What each record's timeline answered, one row per frame that ran one.
    pub timelines: Vec<String>,
    pub report: String,
}

/// Open a movie and write one PNG per frame.
///
/// The report is the JSON a probe or a person reads, and every digest in it is
/// over the bytes on disk, so nothing in it is a recollection.
pub fn play(bytes: &[u8], output: &Path, frames: Option<usize>) -> Result<Played, swf::Refusal> {
    let movie = swf::open(bytes)?;
    // Playability does not depend on a module. A playback that refuses because
    // the GPU's shader is not SPIR-V is a frame no reader ever sees: the cell
    // path paints the same frames, and the module check belongs to the GPU run
    // (`swf-play-gpu`), which is where a draw needs it. The checkout's state is
    // still reported in the receipt, as `not measured` rather than as a refusal.
    if let Some(limit) = frames {
        if limit == 0 {
            return Err(swf::Refusal::new(
                "play-zero-frames",
                "no frame was asked for, so no frame is a result",
            ));
        }
    }

    std::fs::create_dir_all(output).map_err(|error| {
        swf::Refusal::new("output-unwritable", format!("{}: {error}", output.display()))
    })?;

    // Read once, so the receipt and the state cannot describe two runs.
    let gpu = nvbridge::measured();

    // The stage is the same player the window holds, so the receipt and the screen run one walk. Frames
    // advance only when the file's own control records advance them: a movie whose records end after ten
    // ticks is ten frames, never padded to the cap. This replaces the painted-frame loop.
    let mut stage = stage_live::Stage::open(bytes)
        .map_err(|refusal| swf::Refusal::new("play-stage-refused", refusal))?;
    // The caller's cap bounds a cycle, but it never pads a movie past its own length: the frames
    // reported are the frames the file's own records advance to, one pass at most.
    let staged = stage.movie.frames.len();
    let cap = frames.unwrap_or(staged).min(staged).max(1);
    let (width, height) = stage.movie.header.rect.pixels();

    let mut pngs = Vec::new();
    let mut digests = Vec::new();
    let mut reports = Vec::new();
    let mut missing = 0usize;
    let mut frame_rows = String::new();

    // The movie's own actions run **before its frame is painted**, so the frame
    // a `stop` names is the frame that is shown: a renderer that painted first
    // and read the timeline after would show the frame the movie holds past.
    //
    // A record that refuses is recorded **as refused** and the movie holds
    // there: painting on would show frames whose behaviour the file states in
    // an act this renderer did not perform, and a receipt that named a
    // timeline for a refused record would claim a behaviour it never ran.
    let mut timelines: Vec<String> = Vec::new();
    let mut executed = 0usize;
    let mut refusals = 0usize;
    // An init record exists only when the file states one: a row for a record
    // the movie does not carry is a claim the receipt cannot stand behind.
    // Every refusal is named, including the init record's: a count with no name is a refusal nobody
    // can work, and the corpus counted one on swf1 and swf2 that no row carried.
    let mut refusal_names: Vec<String> = Vec::new();
    if !movie.inits.is_empty() {
        let held =
            crate::script::run_labelled(&movie.inits, 0, movie.frames.len(), &movie.label_frames);
        executed += held.executed;
        let mut row = format!(
            "{{\"frame\":\"init\",\"executed\":{},\"timeline\":\"{}\"",
            held.executed,
            held.timeline.name()
        );
        if let Some(refusal) = &held.refused {
            refusals += 1;
            refusal_names.push(refusal.clone());
            row.push_str(&format!(",\"refused\":{}", quote(refusal)));
        }
        row.push('}');
        timelines.push(row);
        // A refused init record no longer zeroes the playback. Ruffle is the reference: an action it cannot
        // run is logged and **the movie still plays**. Zeroing the count was written when a refusal meant the
        // record was unreadable from its first byte; now the action reader keeps every instruction before
        // the byte it refused at, so the frames the movie stages are still the frames the file states. The
        // refusal is in the row above, so a reader can see which record ended early, and `swf2.swf` plays
        // its twelve frames with one refused record instead of refusing the file.
    }

    // Paint one frame per tick the file advanced to. The picture comes from the same painter the
    // window uses, and the playhead is the movie's own: nothing is painted for a frame the file did
    // not advance to, and nothing is padded after the file's records hold.
    let mut painted = 0usize;
    loop {
        let frame = stage.showing();
        let mut canvas = raster::Canvas::new(width, height, stage.movie.background);
        let lanes = stage_live::sprite_lanes(&stage);
        let report = display::paint_with_sprites(&stage.movie, frame, &mut canvas, &lanes);
        missing += report.characters_missing;

        let encoded = png::encode_rgba(canvas.width, canvas.height, &canvas.rgba);
        let path = output.join(format!("frame-{frame:04}.png"));
        std::fs::write(&path, &encoded).map_err(|error| {
            swf::Refusal::new("frame-unwritable", format!("{}: {error}", path.display()))
        })?;

        let digest = sha256::receipt_bytes(&encoded);
        if painted > 0 {
            frame_rows.push(',');
        }
        frame_rows.push_str(&format!(
            "{{\"frame\":{painted},\"png\":\"{}\",\"bytes\":{},\"digest\":\"{}\",\
             \"placements\":{},\"shapes\":{},\"sprites\":{},\"loops_painted\":{},\
             \"loops_unpainted\":{},\"characters_missing\":{},\"pixels\":{}}}",
            path.file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default(),
            encoded.len(),
            digest,
            report.placements,
            report.shapes_painted,
            report.sprites_painted,
            report.loops_painted,
            report.loops_unpainted,
            report.characters_missing,
            report.pixels
        ));

        pngs.push(path);
        digests.push(digest);
        reports.push(report);
        painted += 1;
        if painted >= cap {
            break;
        }
        if !stage.advance() {
            // The file's own records held the movie: an explicit stop, or its frames ran out.
            break;
        }
    }
    executed += stage.executed;
    refusals += stage.refusals.len();
    for row in stage.left.iter() {
        timelines.push(format!(
            "{{\"frame\":\"leaving-file\",\"executed\":0,\"timeline\":\"unstated\",\"left\":{}}}",
            quote(row)
        ));
    }

    let mut report = json::Json::new();
    report
        .object()
        .key("schema")
        .string("swf-cell-runtime.play/1")
        .key("file_digest")
        .string(&sha256::receipt_bytes(bytes))
        .key("compression")
        .string(movie.header.compression.name())
        .key("version")
        .int(u64::from(movie.header.version))
        .key("stage")
        .object()
        .key("width")
        .int(u64::from(width))
        .key("height")
        .int(u64::from(height))
        .end_object()
        .key("frame_rate")
        .number(f64::from(movie.header.frame_rate))
        .key("declared_frames")
        .int(u64::from(movie.header.frame_count))
        .key("staged_frames")
        .int(movie.frames.len() as u64)
        .key("played_frames")
        .int(painted as u64)
        .key("action_records")
        .int(movie.script_records as u64)
        .key("action_instructions_executed")
        .int(executed as u64)
        .key("action_refusals")
        .int(refusals as u64)
        // The names, so a remaining refusal can be worked by its action rather than by a count.
        .key("playhead_loops")
        .int(stage.loops as u64)
        .key("looped_to")
        .int(stage.looped_to.map(|frame| frame as u64).unwrap_or(u64::MAX))
        .key("action_refusals_by_name")
        .raw(&format!(
            "[{}]",
            refusal_names
                .iter()
                .chain(stage.refusals.iter())
                .map(|row| quote(row))
                .collect::<Vec<_>>()
                .join(",")
        ))
        .key("action_records_leaving_the_file")
        .int(stage.left.len() as u64)
        .key("timelines")
        .raw(&format!("[{}]", timelines.join(",")))
        .key("body_bytes")
        .int(movie.body_bytes as u64)
        .key("inflated_bytes")
        .int(movie.inflated_bytes as u64)
        .key("shapes")
        .int(movie.shapes.len() as u64)
        .key("sprites")
        .int(movie.sprites.len() as u64)
        .key("labels")
        .strings(&movie.labels.iter().map(String::as_str).collect::<Vec<_>>())
        .key("unsupported")
        .object();
    for (code, times) in &movie.unsupported {
        report.key(code).int(*times as u64);
    }
    report.end_object().key("unknown_tags").object();
    for (code, times) in &movie.unknown_tags {
        report.key(&code.to_string()).int(*times as u64);
    }
    report
        .end_object()
        .key("characters_missing")
        .int(missing as u64)
        .key("build")
        .string(env!("SWF_BUILD_ID"))
        .key("nvbridge")
        .object()
        .key("join")
        .string(nvbridge::JOIN)
        .key("state")
        .string(nvbridge::state_name(&gpu))
        .key("receipt")
        .string(nvbridge::RECEIPT)
        .key("rendered")
        .bool(gpu.as_ref().map(|run| run.rendered).unwrap_or(false))
        .end_object()
        .key("frames")
        .raw(&format!("[{frame_rows}]"))
        .end_object();
    let report = report.finish();

    Ok(Played {
        frames: painted,
        pngs,
        digests,
        reports,
        missing_characters: missing,
        executed,
        refusals,
        playhead_loops: stage.loops,
        timelines,
        report,
    })
}

/// A refusal's text, as a JSON string: its own words can carry quotes or a
/// backslash, and one quote in a receipt makes the receipt unreadable.
fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// The story a person reads, which the JSON receipt stands behind.
pub fn summary(movie: &swf::Movie) -> String {
    let (width, height) = movie.header.rect.pixels();
    let mut lines = Vec::new();
    lines.push(format!(
        "{} v{} {}x{} at {} fps, {} declared frame(s), {} staged",
        movie.header.compression.name(),
        movie.header.version,
        width,
        height,
        movie.header.frame_rate,
        movie.header.frame_count,
        movie.frames.len()
    ));
    lines.push(format!(
        "{} shape(s), {} sprite(s), {} body byte(s) inflated to {}",
        movie.shapes.len(),
        movie.sprites.len(),
        movie.body_bytes,
        movie.inflated_bytes
    ));
    if !movie.labels.is_empty() {
        lines.push(format!("labels {:?}", movie.labels));
    }
    if !movie.unsupported.is_empty() {
        let named: Vec<String> = movie
            .unsupported
            .iter()
            .map(|(code, times)| format!("{code} x{times}"))
            .collect();
        lines.push(format!("read and not played: {}", named.join(", ")));
    }
    if !movie.action_refusals.is_empty() {
        lines.push(format!(
            "{} action record(s) ended early: {}",
            movie.action_refusals.len(),
            movie.action_refusals.join("; ")
        ));
    }
    if !movie.unknown_tags.is_empty() {
        let named: Vec<String> = movie
            .unknown_tags
            .iter()
            .map(|(code, times)| format!("{code} x{times}"))
            .collect();
        lines.push(format!("unknown tags: {}", named.join(", ")));
    }
    lines.join("\n")
}

/// `info`: the header and the counts, with no frame painted.
pub fn info(bytes: &[u8]) -> Result<String, swf::Refusal> {
    let movie = swf::open(bytes)?;
    Ok(summary(&movie))
}

/// The stage size of a movie, for a caller that only wants the canvas.
pub fn stage_of(movie: &swf::Movie) -> (u32, u32) {
    movie.header.rect.pixels()
}

/// The stage rectangle a movie declares.
pub fn rect_of(movie: &swf::Movie) -> Rect {
    movie.header.rect
}

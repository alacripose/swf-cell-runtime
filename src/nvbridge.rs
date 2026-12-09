//! The devkit's `nvbridge` path, as this renderer reads it.
//!
//! ## Where the record lives
//!
//! The record of the path is the devkit's own `nvbridge` module, imported here as `devkit-nvbridge`
//! (`orchestration-devkit/nvbridge`). Until 2026-12-03 this module restated it: the adapter, the API
//! version, the device node and the conformance warning were a second copy of the same measurements, and a
//! second copy of a measurement is how two readers come to disagree about one driver while each of them looks
//! like a claim.
//!
//! It imports rather than depending on the devkit package, because the devkit depends on *this* project
//! (`orchestration-devkit/src/player.rs` uses `swf_cell_runtime::stage_live::Stage`) and Cargo refuses the
//! cycle by name. Measured on 2026-12-03 with the dependency in place: `error: cyclic package dependency:
//! package 'devkit-example v0.1.0 (...)' depends on itself`, with the cycle printed through both packages
//! (`orchestration-devkit/evidence/nvbridge-cycle.txt`, and `evidence/handoff.jsonl` carries the row).
//!
//! ## What is this project's own, and only this
//!
//! One thing: the receipt of *this program's* GPU run, `reports/shokado-nvbridge.json`. It is read here,
//! never restated elsewhere. A missing receipt is `not measured` and never a default, because "not measured"
//! and "not joined" are different results and a default would merge them.
//!
//! ## What this renderer itself cannot do
//!
//! Draw in process. The driver that was measured is
//! `/usr/lib/x86_64-linux-gnu/libvulkan_dzn.so`, a Linux ICD in the Debian WSL guest; this binary is a
//! Windows PE and loads a Windows `.dll` through `vulkan-1.dll`. So the renderer's GPU path is two steps --
//! it writes the triangles, and `probes/nvbridge_fill.c` draws them in the guest -- and asking this process
//! to submit is refused as `gpu-in-process-unsupported` rather than attempted.

pub use devkit_nvbridge::{
    check_claim, State as PathState, ADAPTER, API_VERSION, CONFORMANCE_WARNING, DEVICE_NODE, ICD,
    LIBRARY, MEASURED as PATH, REFUSALS,
};

use crate::geom::Point;
use crate::swf::Refusal;

/// The component name the devkit's stack record uses.
pub const COMPONENT: &str = "nvbridge";

/// The join's name in the devkit's stack record, kept verbatim.
pub const JOIN: &str = "Shokado SPIR-V -> nvbridge renderer";

/// The receipt a GPU run writes, relative to this project's root.
pub const RECEIPT: &str = "reports/shokado-nvbridge.json";

/// The two stages a `joined` claim rests on, named in the devkit's record.
const DRAW_STAGE: &str = "build a graphics pipeline and submit";
const READBACK_STAGE: &str = "read the frame back";

/// Whether the devkit's record backs a stage of the path, by that stage's own receipt.
///
/// The row and its receipt come from the devkit's record; this module never passes a receipt it invented, so
/// a claim here is answerable by the file the devkit names rather than by a path this renderer chose.
pub fn claim_is_measured(stage: &str) -> bool {
    PATH.iter()
        .find(|row| row.operation.starts_with(stage))
        .map(|row| receipt_exists(row.receipt) && check_claim(row.operation, row.receipt).is_ok())
        .unwrap_or(false)
}

/// Whether the receipt a row names is on disk, from this project or from the office root.
///
/// The record's paths are office-root relative (`projects/swf-cell-runtime/reports/...`) and this crate's
/// tests and probes run from the project, so the candidates are the path itself and its two parents. A
/// missing file is a claim with no measurement, which `check_claim` cannot catch on its own: it reads
/// data and can only test that a receipt was *named*.
fn receipt_exists(path: &str) -> bool {
    ["", "..", "../.."]
        .iter()
        .map(|prefix| std::path::Path::new(prefix).join(path))
        .any(|candidate| candidate.exists())
}

/// One string field of a JSON object, without a JSON parser.
///
/// The receipt is small and this crate has a writer, not a reader. A field that is absent returns `None`,
/// and the caller refuses by name: a default here would be a claim that no run wrote.
fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let at = text.find(&needle)?;
    let rest = &text[at + needle.len()..];
    let colon = rest.find(':')?;
    let value = rest[colon + 1..].trim_start();
    if let Some(stripped) = value.strip_prefix('"') {
        let end = stripped.find('"')?;
        return Some(&stripped[..end]);
    }
    let end = value.find([',', '\n', '}'])?;
    Some(value[..end].trim())
}

/// What this project's GPU run measured, with the digest of the bytes it is read from.
#[derive(Clone, Debug)]
pub struct GpuRun {
    pub path: &'static str,
    pub digest: String,
    pub outcome: String,
    pub rendered: bool,
    pub submitted: bool,
    pub readback: String,
    /// What the run's frame actually shows. `cell-rasterizer` is the choice the receipt records when the GPU
    /// frame is a black clear, and the state name below reads it so the two claims cannot drift apart.
    pub displayed: String,
    pub vertices: usize,
    pub adapter: String,
    pub host: String,
}

/// Read the GPU run's receipt, or refuse by name.
pub fn measured() -> Result<GpuRun, Refusal> {
    let text = std::fs::read_to_string(RECEIPT).map_err(|error| {
        Refusal::new(
            "gpu-receipt-absent",
            format!(
                "{RECEIPT}: {error}; the cell rasterizer is the frame's path until a run writes it"
            ),
        )
    })?;
    let outcome = field(&text, "outcome")
        .ok_or_else(|| Refusal::new("gpu-receipt-field-absent", format!("{RECEIPT}: no outcome")))?
        .to_string();
    let rendered = field(&text, "rendered") == Some("true");
    let submitted = field(&text, "submitted") == Some("true");
    let readback = field(&text, "readback")
        .ok_or_else(|| Refusal::new("gpu-receipt-field-absent", format!("{RECEIPT}: no readback")))?
        .to_string();
    let vertices = field(&text, "recorded_vertices")
        .and_then(|value| value.parse::<usize>().ok())
        .ok_or_else(|| {
            Refusal::new("gpu-receipt-field-absent", format!("{RECEIPT}: no recorded vertex count"))
        })?;
    Ok(GpuRun {
        path: RECEIPT,
        digest: crate::sha256::receipt_bytes(text.as_bytes()),
        outcome,
        rendered,
        submitted,
        readback,
        displayed: field(&text, "displayed").unwrap_or("unnamed").to_string(),
        vertices,
        adapter: field(&text, "adapter").unwrap_or("unnamed").to_string(),
        host: field(&text, "host").unwrap_or("unnamed").to_string(),
    })
}

/// The state a receipt records, with the devkit's record as the authority on the path itself.
///
/// Three results, not two: a draw that ran and a frame that cannot be read back is not "joined" (no frame
/// was produced) and is not "NOT JOINED" (the draw did run on the physical GPU).
///
/// A run that reports a draw and a read-back still only claims `joined` when the receipt's `rendered` is true,
/// its `displayed` is the GPU's own frame, **and** the devkit's record carries both stages. This project's run
/// measured a black clear (`displayed: cell-rasterizer`, `differing_pixels: 76800` with the geometry drawn), so
/// a receipt saying "submitted" is not on its own a claim that the path joined, and `docs/GATES.md`'s open
/// finding says the same thing. Before 2026-12-03 this function read neither field and reported `joined` for
/// exactly that run: the claim contradicted the project's own finding, which is the drift the record exists to
/// catch rather than commit.
pub fn state_name(measured: &Result<GpuRun, Refusal>) -> &'static str {
    match measured {
        Ok(run) if run.submitted && run.readback == "held" => {
            let drew_the_geometry = run.rendered && run.displayed == "gpu";
            if drew_the_geometry && claim_is_measured(DRAW_STAGE) && claim_is_measured(READBACK_STAGE) {
                "joined"
            } else {
                "joined-for-draw"
            }
        }
        Ok(run) if run.submitted => "joined-for-draw",
        Ok(_) => "NOT JOINED",
        Err(_) => "not measured",
    }
}

/// A triangle list, which is what a Vulkan pipeline takes.
#[derive(Clone, Debug, Default)]
pub struct DrawCommand {
    pub vertices: Vec<Point>,
    pub indices: Vec<u32>,
    pub rgba: [u8; 4],
}

/// What a submitted command list would have painted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Submitted {
    pub commands: usize,
    pub triangles: usize,
}

/// Hand a command list to the path from this process.
///
/// It refuses by name rather than returning an empty frame, because an empty frame and a frame nobody could
/// draw look the same to a caller.
pub fn submit(commands: &[DrawCommand]) -> Result<Submitted, Refusal> {
    let triangles = commands.iter().map(|command| command.indices.len() / 3).sum::<usize>();
    Err(Refusal::new(
        "gpu-in-process-unsupported",
        format!(
            "{COMPONENT}: the measured driver is libvulkan_dzn.so inside the Debian WSL guest and this binary \
             is a Windows PE; {triangles} triangles in {} command(s) go through probes/nvbridge_fill.c instead",
            commands.len()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_receipt_is_not_measured_rather_than_not_joined() {
        let missing: Result<GpuRun, Refusal> = Err(Refusal::new("gpu-receipt-absent", ""));
        assert_eq!(state_name(&missing), "not measured");
    }

    #[test]
    fn a_frame_that_is_a_black_clear_is_joined_for_draw_not_joined() {
        // The receipt's own fields: the draw ran and the read-back is held, and the frame the GPU returned is
        // the blank clear (`displayed: cell-rasterizer`, the choice `reports/shokado-nvbridge.json` records).
        // So the claim is the narrower one, which is what `docs/GATES.md`'s open finding says of the same run.
        let run = GpuRun {
            path: RECEIPT,
            digest: String::new(),
            outcome: "joined".to_string(),
            rendered: true,
            submitted: true,
            readback: "held".to_string(),
            displayed: "cell-rasterizer".to_string(),
            vertices: 5040,
            adapter: String::new(),
            host: String::new(),
        };
        assert_eq!(state_name(&Ok(run)), "joined-for-draw");
    }

    #[test]
    fn a_frame_the_gpu_drew_is_joined_when_the_record_backs_both_stages() {
        // The other side of the narrowing: a receipt whose frame the GPU drew, with both stages in the
        // record. Without this case `joined` would be a name no input can produce, which is a comment.
        let run = GpuRun {
            path: RECEIPT,
            digest: String::new(),
            outcome: "joined".to_string(),
            rendered: true,
            submitted: true,
            readback: "held".to_string(),
            displayed: "gpu".to_string(),
            vertices: 5040,
            adapter: String::new(),
            host: String::new(),
        };
        assert_eq!(state_name(&Ok(run)), "joined");
    }

    #[test]
    fn the_record_backs_the_two_stages_a_joined_claim_rests_on() {
        assert!(claim_is_measured(DRAW_STAGE));
        assert!(claim_is_measured(READBACK_STAGE));
    }

    #[test]
    fn a_stage_the_record_does_not_carry_is_refused_rather_than_claimed() {
        assert!(!claim_is_measured("ray tracing"));
        match check_claim("ray tracing", "somewhere") {
            Err(code) => assert!(code.starts_with("nvbridge-operation-unmeasured"), "{code}"),
            Ok(state) => panic!("an unmeasured operation was scored `{state}`"),
        }
    }
}

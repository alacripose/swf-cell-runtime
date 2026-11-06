//! `cell_mount`: adoption with `Mount::watch`'s semantics — digest deduplication and
//! adopt-or-refuse-whole.
//!
//! There is one path through this module per kind. A declaration frame is decoded by the package
//! crate, its digest compared with what is already adopted, and only then is the surface parsed and
//! the receipt taken from `planet_package::mount`; a code frame takes the same path through
//! [`CellMount::adopt_code`], whose receipt names the program and carries no windows. Nothing is
//! stored until every step has passed, so a refusal leaves the mount exactly as it was; and adopting
//! the same bytes twice answers the first adoption instead of adding a second, because the digest is
//! the identity (`AGENTS.md` §9: a retry is idempotent).
//!
//! **A code frame is admitted** (owner ruling, 2026-11-05, `tickets/TICKET-0081-swf-runs.md`). The
//! refusal that remains is the program reader's own: a code payload that is not a program is refused
//! by the code that names why (`program-header`, `program-version`, `program-encoding`, ...).

use planet_package::{Kind, Program, Receipt, Refusal, Refusals, Surface, SurfaceMount};

use crate::package_owner;

/// One adopted package: the receipt the package crate issued, the surface it parsed, and the digest
/// that identifies the bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct Adopted {
    pub receipt: Receipt,
    pub surface: Surface,
    pub digest: String,
    /// **The mount**: which frame each bound window carries, as the package crate answered it.
    pub mount: SurfaceMount,
}

impl Adopted {
    /// The frame this package's mount answers for `window`, or `None` when it bound none.
    ///
    /// The client asks the mount; it never re-resolves a reference, re-checks an extent or guesses a
    /// pairing.
    pub fn frame_of(&self, window: &str) -> Option<&planet_package::CellFrame> {
        self.mount.frame_of(window)
    }

    /// **Every frame the package carries for `window`, in the order it advances them.**
    ///
    /// The mount resolved these — the bound frame first, then each `[timeline]` artifact the package
    /// names, in order — so the client has a cadence to advance without reading a document itself.
    pub fn frames_of(&self, window: &str) -> Vec<&planet_package::CellFrame> {
        self.mount.frames_of(window)
    }
}

/// What the client has adopted, in adoption order.
#[derive(Clone, Debug, Default)]
pub struct CellMount {
    adopted: Vec<Adopted>,
    /// The code lane, in adoption order: the programs a code frame carried.
    programs: Vec<Program>,
    /// The digest of each program's frame, so a dropped file imported twice adopts once.
    program_digests: Vec<String>,
    /// The receipts the code lane's mounts issued, in the same order as `programs`.
    code_receipts: Vec<Receipt>,
}

impl CellMount {
    pub fn new() -> Self {
        CellMount::default()
    }

    /// The adopted packages, oldest first. The sequence in each receipt is its position here.
    pub fn adopted(&self) -> &[Adopted] {
        &self.adopted
    }

    /// The admitted programs, in the order their frames were adopted.
    pub fn programs(&self) -> &[Program] {
        &self.programs
    }

    /// The receipt each admitted program's mount issued.
    pub fn code_receipts(&self) -> &[Receipt] {
        &self.code_receipts
    }

    /// Adopt one declaration package, or refuse it whole.
    ///
    /// The same bytes answer the first adoption and add nothing; a payload the surface grammar
    /// refuses stores nothing. A code frame is not a declaration and is refused here as the wrong
    /// kind: it has its own path, [`CellMount::adopt_code`], because it carries behaviour rather
    /// than a surface.
    pub fn adopt(&mut self, bytes: &[u8], at: u64) -> Result<&Adopted, Refusal> {
        let frame = package_owner::decode(bytes)?;
        let digest = package_owner::digest(&frame);
        if let Some(index) = self.adopted.iter().position(|entry| entry.digest == digest) {
            return Ok(&self.adopted[index]);
        }
        if frame.kind == Kind::Code {
            return Err(Refusal::FrameKind { found: frame.kind.value() });
        }
        let surface = Surface::parse(&frame.payload)?;
        let sequence = self.adopted.len() as u64 + 1;
        let receipt = planet_package::mount(&frame, &surface.id, sequence, sequence - 1, at)?;
        self.adopted.push(Adopted {
            mount: SurfaceMount {
                receipt: receipt.clone(),
                windows: Vec::new(),
            },
            receipt,
            surface,
            digest,
        });
        let index = self.adopted.len() - 1;
        Ok(&self.adopted[index])
    }

    /// Adopt one package together with the frames it declares, or refuse it whole.
    ///
    /// The package is loaded through `planet_package::load_declared`, which resolves every `frame` row
    /// against the frames the package declares and refuses an extent that disagrees with its window.
    /// The mount is then produced from those validated bindings, so this client asks the mount which
    /// frame belongs to which window and never re-resolves, re-checks or re-measures one.
    pub fn adopt_frames(
        &mut self,
        bytes: &[u8],
        frames: &[&str],
        at: u64,
    ) -> Result<&Adopted, Refusals> {
        self.adopt_frames_in(bytes, frames, None, at)
    }

    /// **Adopt one package and read the files its frames name.** `origin` is the directory those
    /// payloads live in; `None` is the inline-only adoption [`CellMount::adopt_frames`] performs.
    pub fn adopt_frames_in(
        &mut self,
        bytes: &[u8],
        frames: &[&str],
        origin: Option<&std::path::Path>,
        at: u64,
    ) -> Result<&Adopted, Refusals> {
        let package = match package_owner::decode(bytes) {
            Ok(package) => package,
            Err(refusal) => {
                let mut problems = Refusals::new();
                problems.refuse(refusal);
                return Err(problems);
            }
        };
        let digest = package_owner::digest(&package);
        if let Some(index) = self.adopted.iter().position(|entry| entry.digest == digest) {
            return Ok(&self.adopted[index]);
        }
        let sequence = self.adopted.len() as u64 + 1;
        let loaded =
            planet_package::load_declared_in(&package, frames, origin, sequence, sequence - 1, at)?;
        let mount = loaded.mount()?;
        self.adopted.push(Adopted {
            receipt: mount.receipt.clone(),
            surface: loaded.surface.clone(),
            digest,
            mount,
        });
        let index = self.adopted.len() - 1;
        Ok(&self.adopted[index])
    }

    /// **Adopt one code frame, or refuse it whole.** The payload is read by the program reader; the
    /// receipt names the program, carries no windows, and the mount's sequence continues after the
    /// declarations adopted before it, so two kinds share one adoption order without sharing a shape.
    ///
    /// The same bytes answer the first adoption; a declaration frame is refused `frame-kind`; a
    /// payload that is not a program is refused with the program reader's own code.
    pub fn adopt_code(&mut self, bytes: &[u8], at: u64) -> Result<&Program, Refusal> {
        let frame = package_owner::decode(bytes)?;
        if frame.kind != Kind::Code {
            return Err(Refusal::FrameKind { found: frame.kind.value() });
        }
        let digest = package_owner::digest(&frame);
        if let Some(index) = self.program_digests.iter().position(|known| known == &digest) {
            return Ok(&self.programs[index]);
        }
        let text = std::str::from_utf8(&frame.payload).map_err(|error| Refusal::Program {
            code: "program-encoding",
            message: format!(
                "the code payload is not UTF-8 at byte {}: {error}",
                error.valid_up_to()
            ),
        })?;
        let program = Program::parse(text).map_err(|refusal| Refusal::Program {
            code: refusal.code(),
            message: refusal.message(),
        })?;
        let sequence = (self.adopted.len() + self.programs.len()) as u64 + 1;
        let receipt = planet_package::mount(&frame, &program.id, sequence, sequence - 1, at)?;
        self.code_receipts.push(receipt);
        self.program_digests.push(digest);
        self.programs.push(program);
        Ok(self.programs.last().expect("the program just pushed"))
    }
}

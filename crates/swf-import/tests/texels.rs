//! The imported package carries the bitmaps' own RGBA texels, and the client paints them as pixel art.
//!
//! The comparison is byte-for-byte in both directions: the importer states a digest of the texels it
//! decoded from the payload, and the test compares it with the digest of the block it read back out
//! of the package's artifact table. No window is opened, so this is client draw-path evidence and not
//! a client witness (`AGENTS.md` §7).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Command;

use planet_client::picture::Picture;
use planet_client::texel;
use planet_package::cellframe::CellFrame;
use planet_package::texels::Texels;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|path| path.parent())
        .expect("the crate sits two levels under the repository root")
        .to_path_buf()
}

fn picture(width: u32, height: u32) -> Picture {
    Picture {
        width,
        height,
        stride: width * 4,
        pixels: vec![0u8; (width * height * 4) as usize],
    }
}

#[test]
fn the_package_carries_the_bitmaps_texels_and_the_client_paints_them() {
    println!("headless true window never opened — evidence about the package, not a client witness");
    let root = root();
    let input = root.join("inputs").join("swf4.swf");
    if !input.is_file() {
        eprintln!("absent: inputs/swf4.swf is not in this checkout, so nothing was proved");
        return;
    }
    let generated = root.join("generated");
    std::fs::create_dir_all(&generated).expect("generated/ is writable");
    let package = generated.join("swf4-texels.pkg");
    let ledger = generated.join("mount-ledger-texels.tsv");
    let output = Command::new(env!("CARGO_BIN_EXE_swf-import"))
        .arg(&input)
        .arg(&package)
        .arg(&ledger)
        .arg("swf4")
        .output()
        .expect("the importer binary runs");
    assert!(output.status.success(), "the importer refused the real package");
    let printed = String::from_utf8_lossy(&output.stdout);

    // What the importer decoded out of the payloads, keyed by character.
    let mut source_digests: BTreeMap<u16, String> = BTreeMap::new();
    let mut refused: Vec<String> = Vec::new();
    for line in printed.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields[0] == "bitmap_texel" {
            let digest_at = fields
                .iter()
                .position(|field| *field == "digest")
                .unwrap_or_else(|| panic!("a digest is stated on {line}"));
            source_digests.insert(
                fields[1].parse().expect("a character id"),
                fields[digest_at + 1].to_string(),
            );
        }
        if fields.len() >= 4 && fields[0] == "bitmap_refused" {
            refused.push(fields[3].to_string());
        }
    }
    // **The four placed cards are the payloads that must decode.** swf4 states them as JPEG bitmaps,
    // which this reader decodes; a placed card that did not decode would be named here, not faked.
    for id in [1348u16, 1353, 1358, 1362] {
        assert!(
            source_digests.contains_key(&id),
            "bitmap {id} is placed by the frame, so its payload must decode; refusals: {refused:?}"
        );
    }

    // What the package carries, read back through the grammar and the texel codec.
    let document =
        std::fs::read_to_string(package.with_extension("frame")).expect("the frame document");
    let mut frame = CellFrame::parse(&document).expect("the grammar reads the frame it carried");
    // **The blocks travel beside the document**, one file each, and the row states the digest. Read
    // them in before decoding, exactly as the client's mount does: a missing or substituted block is
    // a refusal here, not an empty picture.
    frame
        .resolve_external(&package.with_extension("artifacts"))
        .expect("every block the frame places is carried beside it");
    let carried: Vec<Texels> = frame
        .artifacts
        .iter()
        .filter(|artifact| artifact.path.starts_with("bitmap/"))
        .map(|artifact| {
            Texels::decode(&artifact.bytes).unwrap_or_else(|refusal| {
                panic!("artifact {} does not decode: {refusal}", artifact.path)
            })
        })
        .collect();
    println!(
        "bitmap_artifacts {} frame_artifacts {}",
        carried.len(),
        frame.artifacts.len()
    );
    // Artifact rows are written in inventory order and the frame's texel rows state its stage raster
    // first, so the two lists are compared as sets: the claim is that the frame carries exactly the
    // blocks its own rows place, not that two producers happened to sort them the same way.
    let mut carried_ids: Vec<u16> = carried.iter().map(|block| block.id).collect();
    let mut placed: Vec<u16> = frame.texels.iter().map(|place| place.id).collect();
    carried_ids.sort_unstable();
    placed.sort_unstable();
    assert_eq!(
        carried_ids,
        placed,
        "a frame carries exactly the blocks its own texel rows place"
    );

    for block in &carried {
        assert_eq!(
            block.pixels.len(),
            block.width as usize * block.height as usize,
            "bitmap {} carries its full rectangle",
            block.id
        );
        assert!(
            block.distinct_colours() > 8,
            "bitmap {} is a picture rather than a flat block ({} colours)",
            block.id,
            block.distinct_colours()
        );
        assert_eq!(
            Texels::decode(&block.encode()).expect("re-encoding the carried block"),
            *block,
            "bitmap {} survives an encode/decode round trip unchanged",
            block.id
        );
        let source = source_digests
            .get(&block.id)
            .unwrap_or_else(|| panic!("the importer printed texels for bitmap {}", block.id));
        assert_eq!(
            &block.digest(),
            source,
            "bitmap {}: the source texels and the package texels are the same bytes",
            block.id
        );
    }

    // **One textured sprite per texel row, and the coverage counted.** The bake wrote the block into
    // a picture and re-derived rectangles from those pixels; the block now travels to the GPU as a
    // texture layer, so what the client owes is the row's own rectangle and the texels it samples.
    let first = &carried[0];
    // The frame's texel rows are cell rectangles, and a cell is 8 by 16 pixels.
    let coverage = texel::coverage(&frame, 8, 16);
    assert_eq!(
        coverage.regions,
        frame.texels.len(),
        "every carried placement is covered"
    );
    assert!(
        coverage.pixels > 0,
        "the covered texels are counted, not assumed"
    );
    let sprites = planet_client::batch::sprites(&frame, &carried, 8, 16);
    assert_eq!(sprites.len(), frame.texels.len(), "one textured quad per texel row");
    assert!(
        sprites.iter().all(|sprite| sprite.w > 0 && sprite.h > 0),
        "every sprite states a non-empty rectangle"
    );
    let colours: BTreeSet<[u8; 4]> = first
        .pixels
        .iter()
        .copied()
        .filter(|pixel| pixel[3] != 0)
        .collect();
    println!(
        "textured_sprites {} painted {} colours {}",
        sprites.len(),
        coverage.pixels,
        colours.len()
    );
    assert!(
        colours.len() > 8,
        "the carried block is pixel art ({} colours), not one mean colour",
        colours.len()
    );
}

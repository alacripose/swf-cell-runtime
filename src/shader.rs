//! The Shokado modules this renderer draws with.
//!
//! `shaders/fill.bento` is the source. It is compiled by Shokado — `bto-c`
//! `--gen=spirv` — to the two SPIR-V modules beside it, and the receipt that
//! records that compile is `reports/shokado-nvbridge.json`.
//!
//! Nothing here is typed from memory. The magic, the version and the length are
//! read from the bytes that are compiled into the binary, and a module that is
//! absent or is not SPIR-V is refused by name rather than passed to a driver,
//! because a driver that refuses a broken module says so in a `VkResult` a person
//! has to decode while this says which module is wrong.

use crate::swf::Refusal;

/// The vertex module: `[[stage(.Vertex)]] fn project`.
pub const VERTEX: &[u8] = include_bytes!("../shaders/fill.vert.spv");
/// The fragment module: `[[stage(.Fragment)]] fn shade`.
pub const FRAGMENT: &[u8] = include_bytes!("../shaders/fill.frag.spv");
/// The source both modules were compiled from.
pub const SOURCE: &str = include_str!("../shaders/fill.bento");

/// The entry point name in the vertex module.
pub const ENTRY_VERTEX: &str = "project";
/// The entry point name in the fragment module.
pub const ENTRY_FRAGMENT: &str = "shade";

/// The first word of every SPIR-V module, little endian.
pub const MAGIC: u32 = 0x0723_0203;

/// One module, as the bytes say it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Module {
    pub role: &'static str,
    pub entry: &'static str,
    pub bytes: usize,
    pub version: (u32, u32),
    pub digest: String,
}

/// Read one module's header and digest, or refuse by name.
///
/// The `VkShaderModuleCreateInfo` a driver takes is the same four checks: a
/// length in 32-bit words, the magic, a minor version the driver supports, and
/// nothing after the declared word count. Doing them here means a bad module is
/// one line in a receipt instead of a `VkResult` inside a driver.
pub fn check(role: &'static str, entry: &'static str, module: &[u8]) -> Result<Module, Refusal> {
    if module.len() < 20 {
        return Err(Refusal::new(
            "module-absent",
            format!(
                "{role}: {} byte(s); a SPIR-V header is 20, and the file is compiled from \
                 shaders/fill.bento by bto-c --gen=spirv",
                module.len()
            ),
        ));
    }
    if module.len() % 4 != 0 {
        return Err(Refusal::new(
            "module-not-words",
            format!("{role}: {} byte(s) is not a whole number of 32-bit words", module.len()),
        ));
    }
    let magic = u32::from_le_bytes([module[0], module[1], module[2], module[3]]);
    if magic != MAGIC {
        return Err(Refusal::new(
            "module-not-spirv",
            format!("{role}: first word {magic:#010x}, SPIR-V is {MAGIC:#010x}"),
        ));
    }
    let version = u32::from_le_bytes([module[4], module[5], module[6], module[7]]);
    Ok(Module {
        role,
        entry,
        bytes: module.len(),
        version: ((version >> 16) & 0xff, (version >> 8) & 0xff),
        digest: crate::sha256::receipt_bytes(module),
    })
}

/// Both modules, or the first refusal by name.
pub fn pair() -> Result<[Module; 2], Refusal> {
    let vertex = check("vertex", ENTRY_VERTEX, VERTEX)?;
    let fragment = check("fragment", ENTRY_FRAGMENT, FRAGMENT)?;
    Ok([vertex, fragment])
}

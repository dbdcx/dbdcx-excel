//! The memory of the extension. How much there is depends on the host and on other queries, and an allocation that fails
//! in a library ends the runtime. So what may be large is checked before.

use std::hint::black_box;

use dbdcx::Error;
use dbdcx::runtime::logging::Level;
use serde_json::json;

use crate::log;

/// For everything besides the file and its texts, like batches.
const WORKING_MEMORY: u64 = 8 * 1024 * 1024;

pub fn too_large() -> Error {
    Error::new("the file is too large for the memory of the extension")
}

/// Fails if the working memory and the texts of a file, which have this size in XML, would not fit.
pub fn check(xml_bytes: u64) -> Result<(), Error> {
    // Short texts need the most: each has an allocation and an entry in a list, which is copied when it grows
    let bytes = (xml_bytes.saturating_mul(5) / 2).saturating_add(WORKING_MEMORY);
    let mut memory = Vec::<u8>::new();
    let reserved = usize::try_from(bytes)
        .ok()
        .and_then(|bytes| memory.try_reserve_exact(bytes).ok());
    if reserved.is_none() {
        // Users learn that the file is too large, those who run the host by how much
        log(
            Level::Error,
            "too-large",
            json!({"xml_bytes": xml_bytes, "needed_bytes": bytes}),
        );
        return Err(too_large());
    }
    // Else the compiler may remove the allocation
    black_box(memory);
    Ok(())
}

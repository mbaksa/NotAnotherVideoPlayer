//! Picture LUTs (NAVP): 3D color tables the GPU applies to an image as it is
//! drawn (`Window::paint_image_with_lut`), so a video player can lay a
//! creative look over each frame at no cost to the CPU.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// A 3D LUT: `size` points a side, RGBA8 with red fastest, then green,
/// then blue (as .cube files list them).
pub struct PictureLut {
    /// Points a side.
    pub size: u32,
    /// `size`³ × 4 bytes.
    pub rgba: Arc<[u8]>,
}

type Registry = HashMap<u32, (u64, Arc<PictureLut>)>;
static LUTS: Mutex<Option<Registry>> = Mutex::new(None);
static CHANGES: AtomicU64 = AtomicU64::new(1);

/// Sets (or, with `None`, removes) the LUT with id `id` (1..2²⁴).
pub fn set_picture_lut(id: u32, lut: Option<PictureLut>) {
    let mut luts = LUTS.lock().unwrap_or_else(|e| e.into_inner());
    let luts = luts.get_or_insert_with(HashMap::new);
    match lut {
        Some(lut) if lut.size >= 2 && lut.rgba.len() == (lut.size as usize).pow(3) * 4 => {
            luts.insert(id, (CHANGES.fetch_add(1, Ordering::Relaxed), Arc::new(lut)));
        }
        _ => {
            luts.remove(&id);
        }
    }
}

/// The LUT with id `id` and a number that changes when it does.
#[cfg_attr(not(any(target_os = "linux", target_os = "freebsd")), allow(dead_code))]
pub(crate) fn picture_lut(id: u32) -> Option<(u64, Arc<PictureLut>)> {
    LUTS.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&id).cloned()
}

/// Whether this platform's renderer applies picture LUTs (Linux and
/// FreeBSD so far); elsewhere images are drawn without them.
pub fn picture_luts_supported() -> bool {
    cfg!(any(target_os = "linux", target_os = "freebsd"))
}

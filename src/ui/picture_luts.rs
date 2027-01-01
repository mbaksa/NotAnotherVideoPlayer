//! Creative looks handed to the GPU (gpui's picture LUTs, NAVP's patch):
//! each look table gets an id while something holds it, and pictures are
//! drawn through it (`Window::paint_image_with_lut`).

use crate::engine::color::LookTable;
use std::sync::{Arc, Weak};

/// A look to draw a picture through: gpui's LUT id and how much of it.
pub type GpuLook = Option<(u32, f32)>;

static KNOWN: parking_lot::Mutex<Vec<(Weak<LookTable>, u32)>> = parking_lot::Mutex::new(Vec::new());

/// The id `look`'s table has on the GPU (given to gpui the first time),
/// and its mix.
pub fn gpu_look(look: Option<&Arc<LookTable>>) -> GpuLook {
    let look = look?;
    let mut known = KNOWN.lock();
    // Tables no one holds any more leave the GPU.
    known.retain(|(w, id)| {
        let alive = w.strong_count() > 0;
        if !alive {
            gpui::set_picture_lut(*id, None);
        }
        alive
    });
    if let Some((_, id)) = known.iter().find(|(w, _)| w.as_ptr() == Arc::as_ptr(look)) {
        return Some((*id, look.mix));
    }
    let id = (1..).find(|i| known.iter().all(|(_, k)| k != i)).unwrap_or(1);
    let (size, rgba) = look.table.rgba8();
    gpui::set_picture_lut(id, Some(gpui::PictureLut { size, rgba: rgba.into() }));
    known.push((Arc::downgrade(look), id));
    Some((id, look.mix))
}

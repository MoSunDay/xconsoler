//! Double-buffered `wl_shm` `Argb8888` swapchain layout, slot allocation,
//! release-safe slot picking, and `ext_background_effect_v1` blur syncing.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::shm::raw::RawPool;
use smithay_client_toolkit::shm::Shm;
use wayland_client::protocol::{wl_buffer, wl_region, wl_shm, wl_surface};
use wayland_client::{Dispatch, QueueHandle};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1,
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};

/// One double-buffered `wl_shm` slot tracked by its compositor release flag.
pub struct BufferSlot {
    pub buffer: wl_buffer::WlBuffer,
    pub free: Arc<AtomicBool>,
    pub offset: usize,
    pub byte_len: usize,
}

/// Pure layout geometry for a double-buffered `Argb8888` SHM pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShmLayout {
    pub physical_w: u32,
    pub physical_h: u32,
    pub stride: u32,
    pub frame_bytes: usize,
    pub pool_bytes: usize,
}

/// Compute double-buffered `Argb8888` SHM pool geometry at integer HiDPI scale `1..=4`.
pub fn compute_shm_layout(logical_w: u32, logical_h: u32, scale: u32) -> ShmLayout {
    let s = scale.clamp(1, 4);
    let pw = logical_w.max(1).saturating_mul(s);
    let ph = logical_h.max(1).saturating_mul(s);
    let stride = pw.saturating_mul(4);
    let frame_bytes = (stride as usize).saturating_mul(ph as usize);
    let pool_bytes = frame_bytes.saturating_mul(2).max(4096);
    ShmLayout {
        physical_w: pw,
        physical_h: ph,
        stride,
        frame_bytes,
        pool_bytes,
    }
}

/// Pure slot selection for double buffering: prefers a free slot different
/// from `attached` to prevent wlroots `wl_buffer.release` deadlocks.
pub fn pick_free_slot(slots_free: &[bool], attached: usize) -> Option<usize> {
    slots_free
        .iter()
        .enumerate()
        .find(|&(i, &free)| free && i != attached)
        .or_else(|| slots_free.iter().enumerate().find(|&(_, &free)| free))
        .map(|(i, _)| i)
}

pub(crate) fn destroy_slots(slots: &mut Vec<BufferSlot>, attached: &mut usize) {
    for slot in slots.drain(..) {
        slot.buffer.destroy();
    }
    *attached = usize::MAX;
}

pub(crate) fn ensure_double_slots<D>(
    pool: &mut RawPool,
    slots: &mut Vec<BufferSlot>,
    attached: &mut usize,
    layout: ShmLayout,
    shm: &Shm,
    qh: &QueueHandle<D>,
) -> Result<(), String>
where
    D: Dispatch<wl_buffer::WlBuffer, Arc<AtomicBool>> + 'static,
{
    if slots.len() == 2 && slots[0].byte_len == layout.frame_bytes {
        return Ok(());
    }
    destroy_slots(slots, attached);
    // Replace the backing RawPool on every geometry change so a compositor
    // still reading the previous frame never sees overwritten pixels, and
    // peak SHM memory (e.g. from `/settings`) is immediately reclaimed.
    *pool = RawPool::new(layout.pool_bytes, shm)
        .map_err(|e| format!("wl_shm pool alloc: {e}"))?;
    for i in 0..2 {
        let offset = i * layout.frame_bytes;
        let free = Arc::new(AtomicBool::new(true));
        let buffer = pool.create_buffer(
            offset as i32,
            layout.physical_w as i32,
            layout.physical_h as i32,
            layout.stride as i32,
            wl_shm::Format::Argb8888,
            Arc::clone(&free),
            qh,
        );
        slots.push(BufferSlot {
            buffer,
            free,
            offset,
            byte_len: layout.frame_bytes,
        });
    }
    Ok(())
}

pub(crate) fn sync_surface_blur<D>(
    enabled: bool,
    mgr: Option<&ExtBackgroundEffectManagerV1>,
    slot: &mut Option<ExtBackgroundEffectSurfaceV1>,
    compositor: &CompositorState,
    surface: &wl_surface::WlSurface,
    logical_size: (u32, u32),
    qh: &QueueHandle<D>,
) where
    D: Dispatch<ExtBackgroundEffectSurfaceV1, ()> + Dispatch<wl_region::WlRegion, ()> + 'static,
{
    if !enabled {
        clear_surface_blur(slot);
        return;
    }
    let Some(mgr) = mgr else {
        return;
    };
    let region = compositor.wl_compositor().create_region(qh, ());
    region.add(0, 0, logical_size.0 as i32, logical_size.1 as i32);
    let eff = slot.get_or_insert_with(|| mgr.get_background_effect(surface, qh, ()));
    eff.set_blur_region(Some(&region));
    region.destroy();
}

pub(crate) fn clear_surface_blur(slot: &mut Option<ExtBackgroundEffectSurfaceV1>) {
    if let Some(eff) = slot.take() {
        eff.set_blur_region(None);
        eff.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shm_layout_scales_and_clamps_safely() {
        let l1 = compute_shm_layout(720, 240, 1);
        assert_eq!((l1.physical_w, l1.physical_h, l1.stride), (720, 240, 2880));
        assert_eq!(l1.frame_bytes, 720 * 240 * 4);
        assert_eq!(l1.pool_bytes, l1.frame_bytes * 2);

        let l2 = compute_shm_layout(720, 240, 2);
        assert_eq!((l2.physical_w, l2.physical_h), (1440, 480));
        assert_eq!(l2.frame_bytes, l1.frame_bytes * 4);

        let l0 = compute_shm_layout(0, 0, 99);
        assert_eq!((l0.physical_w, l0.physical_h), (4, 4));
        assert!(l0.pool_bytes >= 4096);
    }

    #[test]
    fn double_buffer_slot_picker_avoids_attached_and_reports_busy() {
        assert_eq!(pick_free_slot(&[true, true], 0), Some(1));
        assert_eq!(pick_free_slot(&[true, true], 1), Some(0));
        assert_eq!(pick_free_slot(&[true, false], 1), Some(0));
        assert_eq!(pick_free_slot(&[false, false], 0), None);
        assert_eq!(pick_free_slot(&[], usize::MAX), None);
    }
}

//! Double-buffered `wl_shm` `Argb8888` swapchain layout, slot allocation,
//! release-safe slot picking, and `ext_background_effect_v1` blur syncing.

use std::sync::atomic::{AtomicBool, Ordering};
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
    pub physical_w: u32,
    pub physical_h: u32,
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

/// Destroy any retired `wl_buffer`s that the compositor has released.
pub(crate) fn reap_retired(retired: &mut Vec<(wl_buffer::WlBuffer, Arc<AtomicBool>)>) {
    retired.retain(|(buf, free)| {
        if free.load(Ordering::SeqCst) {
            buf.destroy();
            false
        } else {
            true
        }
    });
}

/// Move slots into `retired` (destroying already-free buffers immediately and
/// keeping compositor-held buffers alive until `wl_buffer.release` fires).
pub(crate) fn retire_halves(
    halves: &mut [Option<BufferSlot>; 2],
    retired: &mut Vec<(wl_buffer::WlBuffer, Arc<AtomicBool>)>,
    attached: &mut usize,
) {
    for slot in halves.iter_mut().filter_map(Option::take) {
        if slot.free.load(Ordering::SeqCst) {
            slot.buffer.destroy();
        } else {
            retired.push((slot.buffer, slot.free));
        }
    }
    *attached = usize::MAX;
}

/// Force-destroy all active and retired buffers on final surface teardown.
pub(crate) fn destroy_all_slots(
    halves: &mut [Option<BufferSlot>; 2],
    retired: &mut Vec<(wl_buffer::WlBuffer, Arc<AtomicBool>)>,
    attached: &mut usize,
) {
    for slot in halves.iter_mut().filter_map(Option::take) {
        slot.buffer.destroy();
    }
    for (buf, _) in retired.drain(..) {
        buf.destroy();
    }
    *attached = usize::MAX;
}

/// True when at least one SHM half is currently free (or not yet allocated),
/// allowing callers to skip expensive scene construction/rendering before
/// acquiring a slot on `Busy` frames.
pub(crate) fn has_free_half_slot(halves: &[Option<BufferSlot>; 2], attached: usize) -> bool {
    let free_flags = [
        halves[0]
            .as_ref()
            .is_none_or(|s| s.free.load(Ordering::SeqCst)),
        halves[1]
            .as_ref()
            .is_none_or(|s| s.free.load(Ordering::SeqCst)),
    ];
    pick_free_slot(&free_flags, attached).is_some()
}

/// Result of acquiring a double-buffered SHM half: `slot` index plus whether
/// the underlying buffer was freshly created/resized (requiring a full redraw
/// rather than incremental buffer-age=2 damage).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AcquiredHalf {
    pub slot: usize,
    pub fresh_buffer: bool,
    pub fresh_pool: bool,
}

/// Acquire a free disjoint SHM half for `layout`, reusing the high-water-mark
/// `RawPool` across candidate-count height changes without `memfd_create` /
/// kernel minor page faults or touching the compositor's active half.
#[allow(clippy::too_many_arguments)]
pub(crate) fn acquire_half_slot<D>(
    pool: &mut Option<RawPool>,
    slot_capacity: &mut usize,
    halves: &mut [Option<BufferSlot>; 2],
    retired: &mut Vec<(wl_buffer::WlBuffer, Arc<AtomicBool>)>,
    attached: &mut usize,
    layout: ShmLayout,
    scale: u32,
    min_hint: (u32, u32),
    shm: &Shm,
    qh: &QueueHandle<D>,
) -> Result<Option<AcquiredHalf>, String>
where
    D: Dispatch<wl_buffer::WlBuffer, Arc<AtomicBool>> + 'static,
{
    reap_retired(retired);

    // Pre-size each disjoint half at least to `min_hint` at current HiDPI
    // scale so height changes stay inside the existing `RawPool` without
    // oversizing smaller overlays (e.g. voice pill uses 520x220 vs launcher 720x560).
    let min_bar_cap = compute_shm_layout(min_hint.0, min_hint.1, scale).frame_bytes;
    let mut fresh_pool = false;
    if pool.is_none() || layout.frame_bytes > *slot_capacity {
        let new_cap = layout.frame_bytes.max(min_bar_cap).max(4096);
        retire_halves(halves, retired, attached);
        let fresh = RawPool::new(new_cap.saturating_mul(2), shm)
            .map_err(|e| format!("wl_shm pool alloc: {e}"))?;
        *pool = Some(fresh);
        *slot_capacity = new_cap;
        fresh_pool = true;
    }

    let free_flags = [
        halves[0]
            .as_ref()
            .is_none_or(|s| s.free.load(Ordering::SeqCst)),
        halves[1]
            .as_ref()
            .is_none_or(|s| s.free.load(Ordering::SeqCst)),
    ];
    let Some(idx) = pick_free_slot(&free_flags, *attached) else {
        return Ok(None);
    };

    let needs_buf = halves[idx].as_ref().is_none_or(|s| {
        s.physical_w != layout.physical_w || s.physical_h != layout.physical_h
    });
    if needs_buf {
        if let Some(old) = halves[idx].take() {
            // Guaranteed free by `free_flags[idx]`, so destroy is spec-legal.
            old.buffer.destroy();
        }
        let offset = idx * (*slot_capacity);
        let free = Arc::new(AtomicBool::new(true));
        let raw_pool = pool.as_mut().expect("pool initialized above");
        let buffer = raw_pool.create_buffer(
            offset as i32,
            layout.physical_w as i32,
            layout.physical_h as i32,
            layout.stride as i32,
            wl_shm::Format::Argb8888,
            Arc::clone(&free),
            qh,
        );
        halves[idx] = Some(BufferSlot {
            buffer,
            free,
            offset,
            byte_len: layout.frame_bytes,
            physical_w: layout.physical_w,
            physical_h: layout.physical_h,
        });
    }
    Ok(Some(AcquiredHalf {
        slot: idx,
        fresh_buffer: fresh_pool || needs_buf,
        fresh_pool,
    }))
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

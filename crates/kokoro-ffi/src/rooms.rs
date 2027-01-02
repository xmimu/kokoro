//! Host-side geometric acoustics, independent of a running engine.
use super::*;
use kokoro_spatial::rooms::{
    AcousticSolution, MAX_LAYERS, MAX_PORTALS, MAX_RAYS, Portal, PortalPath, RoomBake, SlidingPanel,
};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct KokoroPortal {
    pub rooms: [u32; 2],
    pub center: [f32; 3],
    pub extent: [f32; 3],
    pub open: f32,
}
#[repr(C)]
pub struct KokoroPortalPath {
    pub hops: u32,
    pub apparent: [f32; 3],
    pub distance: f32,
    pub excess_seconds: f32,
    pub bands: [f32; 3],
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_portal_path(
    portals: *const KokoroPortal,
    count: u32,
    ear_room: u32,
    ear: *const f32,
    source_room: u32,
    source: *const f32,
    out: *mut KokoroPortalPath,
) -> i32 {
    guard(|| {
        if ear.is_null() || source.is_null() || out.is_null() || (count != 0 && portals.is_null()) {
            return KOKORO_ERR_NULL;
        }
        if count as usize > MAX_PORTALS
            || !ear.is_aligned()
            || !source.is_aligned()
            || !out.is_aligned()
            || (count > 0 && !portals.is_aligned())
        {
            return KOKORO_ERR_INVALID;
        }
        let plan = ffi_try!(unsafe { portal_plan(portals, count) });
        let Some(p) = PortalPath::find(
            &plan[..count as usize],
            ear_room,
            unsafe { *ear.cast::<[f32; 3]>() },
            source_room,
            unsafe { *source.cast::<[f32; 3]>() },
        ) else {
            return KOKORO_ERR_INVALID;
        };
        unsafe {
            out.write(KokoroPortalPath {
                hops: p.hops as u32,
                apparent: p.apparent,
                distance: p.distance,
                excess_seconds: p.excess_seconds,
                bands: p.bands,
            })
        };
        KOKORO_OK
    })
}

unsafe fn portal_plan(ptr: *const KokoroPortal, count: u32) -> Result<[Portal; MAX_PORTALS], i32> {
    if count as usize > MAX_PORTALS {
        return Err(KOKORO_ERR_INVALID);
    }
    let mut plan = [Portal {
        rooms: [0, 1],
        center: [0.; 3],
        extent: [0.; 3],
        open: 0.,
    }; MAX_PORTALS];
    for (p, v) in plan.iter_mut().zip(unsafe { input_slice(ptr, count) }?) {
        *p = Portal {
            rooms: v.rooms,
            center: v.center,
            extent: v.extent,
            open: v.open,
        };
    }
    Ok(plan)
}

#[repr(C)]
pub struct KokoroSlidingPanel {
    pub portal_index: u32,
    pub offset: [f32; 3],
    pub transmission: [f32; 3],
}
#[repr(C)]
pub struct KokoroMaterialRay {
    pub count: u32,
    pub layers: [[f32; 3]; MAX_LAYERS],
}
#[repr(C)]
pub struct KokoroAcousticSolution {
    pub hits: u32,
    pub blocked: f32,
    pub transmission: [f32; 3],
    pub gain: [f32; 3],
    pub apparent: [f32; 3],
    pub excess_seconds: f32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_solve_propagation(
    portals: *const KokoroPortal,
    portal_count: u32,
    panels: *const KokoroSlidingPanel,
    panel_count: u32,
    rays: *const KokoroMaterialRay,
    ray_count: u32,
    ear_room: u32,
    ear: *const f32,
    source_room: u32,
    source: *const f32,
    out: *mut KokoroAcousticSolution,
) -> i32 {
    guard(|| {
        if ear.is_null() || source.is_null() || out.is_null() {
            return KOKORO_ERR_NULL;
        }
        if !ear.is_aligned()
            || !source.is_aligned()
            || !out.is_aligned()
            || panel_count > portal_count
            || !(1..=MAX_RAYS).contains(&(ray_count as usize))
        {
            return KOKORO_ERR_INVALID;
        }
        let plan = ffi_try!(unsafe { portal_plan(portals, portal_count) });
        let mut doors = [SlidingPanel::default(); MAX_PORTALS];
        for (d, p) in doors
            .iter_mut()
            .zip(ffi_try!(unsafe { input_slice(panels, panel_count) }))
        {
            *d = SlidingPanel {
                portal_index: p.portal_index as usize,
                offset: p.offset,
                transmission: p.transmission,
            };
        }
        let mut layers: [&[[f32; 3]]; MAX_RAYS] = [&[]; MAX_RAYS];
        for (slot, ray) in layers
            .iter_mut()
            .zip(ffi_try!(unsafe { input_slice(rays, ray_count) }))
        {
            let Some(hits) = ray.layers.get(..ray.count as usize) else {
                return KOKORO_ERR_INVALID;
            };
            *slot = hits;
        }
        let Some(s) = AcousticSolution::solve(
            &plan[..portal_count as usize],
            &doors[..panel_count as usize],
            &layers[..ray_count as usize],
            ear_room,
            unsafe { *ear.cast::<[f32; 3]>() },
            source_room,
            unsafe { *source.cast::<[f32; 3]>() },
        ) else {
            return KOKORO_ERR_INVALID;
        };
        unsafe {
            out.write(KokoroAcousticSolution {
                hits: s.hits as u32,
                blocked: s.blocked,
                transmission: s.transmission,
                gain: s.gain,
                apparent: s.apparent,
                excess_seconds: s.excess_seconds,
            })
        };
        KOKORO_OK
    })
}

#[repr(C)]
pub struct KokoroRoomBake {
    pub size: [f32; 3],
    pub source: [f32; 3],
    pub ear: [f32; 3],
    pub surfaces: [f32; 6],
    pub order: u32,
    pub rate: u32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_bake_room(
    input: *const KokoroRoomBake,
    pcm: *mut f32,
    capacity: u32,
) -> i32 {
    guard(|| {
        if input.is_null() || pcm.is_null() && capacity != 0 {
            return KOKORO_ERR_NULL;
        }
        if !input.is_aligned() || !pcm.is_aligned() {
            return KOKORO_ERR_INVALID;
        }
        let i = unsafe { &*input };
        let Some(ir) = (RoomBake {
            size: i.size,
            source: i.source,
            ear: i.ear,
            surfaces: i.surfaces,
            order: i.order,
            rate: i.rate,
        })
        .bake() else {
            return KOKORO_ERR_INVALID;
        };
        if !pcm.is_null() {
            if (capacity as usize) < ir.len() {
                return KOKORO_ERR_CAPACITY;
            }
            unsafe { std::ptr::copy_nonoverlapping(ir.as_ptr(), pcm, ir.len()) };
        }
        ir.len() as i32
    })
}

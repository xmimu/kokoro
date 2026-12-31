//! Host-side geometric acoustics, independent of a running engine.
use super::*;
use kokoro_spatial::rooms::{MAX_PORTALS, Portal, PortalPath, RoomBake};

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
        let mut plan = [Portal {
            rooms: [0, 1],
            center: [0.; 3],
            extent: [0.; 3],
            open: 0.,
        }; MAX_PORTALS];
        for (i, p) in plan[..count as usize].iter_mut().enumerate() {
            let v = unsafe { *portals.add(i) };
            *p = Portal {
                rooms: v.rooms,
                center: v.center,
                extent: v.extent,
                open: v.open,
            };
        }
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

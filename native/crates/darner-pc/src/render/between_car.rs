//! Where the player's car is in a frame, for FSR frame generation ([`super::between_passes`]).
//!
//! The engine marks everything that belongs to a vehicle in the stencil beside the depth, all of them alike. The player's is the one that stands
//! still on the screen where the title's camera holds it, and it goes as far as the depth has no jump. Around it is a zone its shadow can fall into.
//! `shaders/between_car.hlsl` finds it in seven passes, from our copies of the frame's depth and motion ([`super::generate::Copies`]), and writes a
//! picture as large as the frame is drawn: AMD's generator takes one for a lens's distortion, whose values stay so small here that they move nothing.
//!
//! Without a car it is the player on foot (`Macko/hustler-amd 5a53209`): the person who stays on the screen near its middle while the ground goes by.
//! Only the zone of the shadow is marked then (arms and legs swing, so no body pixel is held).
//!
//! (Ported from `Macko/hustler-amd` `2705618c` + `8090614` + `5a53209`, after LarpCity's `fgcar/mask.rs`, GPL-3.0-or-later, by c0ldpiston and P2xe1.)
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::generate::{Lie, plain, texture, turn};
use crate::d3d::err;

const CODE: [&[u8]; 7] = [
    include_bytes!("../../shaders/between_car_0.dxil"),
    include_bytes!("../../shaders/between_car_1.dxil"),
    include_bytes!("../../shaders/between_car_2.dxil"),
    include_bytes!("../../shaders/between_car_3.dxil"),
    include_bytes!("../../shaders/between_car_4.dxil"),
    include_bytes!("../../shaders/between_car_5.dxil"),
    include_bytes!("../../shaders/between_car_6.dxil"),
];
/// The passes by their numbers in the shader.
const NEAREST: usize = 0;
const MARK: usize = 1;
const ROWS: usize = 2;
const COLUMNS: usize = 3;
const FIELD: usize = 4;
const BOX: usize = 5;
const UNDER: usize = 6;
/// The mark spreads along the rows and then the columns so often.
const SPREADS: usize = 4;
/// The longest row or column it spreads along.
const LONGEST: u32 = 4096;

/// Views a frame has: four that are read, four that are written.
const VIEWS: u32 = 8;
/// Frames that may be recorded and not yet drawn: more than there are lists in the air, on either queue.
const FRAMES: u32 = 16;

/// The stencil's bits: of any part of a vehicle, and of a body (these, and of them those).
const VEHICLE: u32 = 0x40;
const BODY: [u32; 2] = [0x43, 0x42];

/// The bits of the upscaler/generator flags: motion as large as the output, and depth inverted.
pub(super) const LARGE_MOTION: u32 = 1 << 1;
pub(super) const INVERTED: u32 = 1 << 3;

/// `Settings` of the shader.
#[repr(C)]
struct Settings {
    render: [u32; 2],
    motion_size: [u32; 2],
    motion_scale: [f32; 2],
    vehicle: u32,
    body: [u32; 2],
    inverted: u32,
    before: u32,
    unit: f32,
    zone: f32,
    zoom: f32,
    follow_share: f32,
    foot_share: f32,
}
const WORDS: u32 = (size_of::<Settings>() / 4) as u32;
const _: () = assert!(WORDS == 16);

/// The car the camera follows goes at most this share of the road's way from one frame to the next, once it is fast: it is known by that without a
/// frame before (`Macko/hustler-amd 8090614`). `DARNER_FG_CAR_FOLLOW=0` (or `LARP_FG_CAR_FOLLOW=0`): only by standing still.
const FOLLOWED: f32 = 0.2;

fn share_or_zero(primary: &str, legacy: &str, default: f32) -> f32 {
    let raw = std::env::var(primary).ok().or_else(|| std::env::var(legacy).ok());
    if raw.as_deref().is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")) {
        0.0
    } else {
        default
    }
}

fn followed() -> f32 {
    static SHARE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *SHARE.get_or_init(|| share_or_zero("DARNER_FG_CAR_FOLLOW", "LARP_FG_CAR_FOLLOW", FOLLOWED))
}

/// The player on foot goes at most this share of the ground's way, or is somebody the player runs past (`Macko/hustler-amd 5a53209`).
/// `DARNER_FG_FOOT_FIX=0` (or `LARP_FG_FOOT_FIX=0`): on foot nothing is looked for.
const ON_FOOT: f32 = 0.25;

fn on_foot() -> f32 {
    static SHARE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *SHARE.get_or_init(|| share_or_zero("DARNER_FG_FOOT_FIX", "LARP_FG_FOOT_FIX", ON_FOOT))
}

/// What is known of a frame, its textures at home.
pub(super) struct Of<'a> {
    pub(super) depth: &'a ID3D12Resource,
    pub(super) motion: &'a ID3D12Resource,
    pub(super) render: [u32; 2],
    pub(super) motion_scale: [f32; 2],
    /// The FSR context flags (`LARGE_MOTION`, `INVERTED`).
    pub(super) flags: u32,
    /// Vertical FOV (radians).
    pub(super) angle: f32,
    /// Nothing is known of the frame before.
    pub(super) reset: bool,
}

/// A marked pixel's value: less than half a pixel once the generator takes it times the size, so that it moves nothing.
fn unit([width, height]: [u32; 2]) -> f32 {
    0.49 / width.max(height).max(1) as f32
}

/// How much larger what stands still before the camera gets when the angle goes from `before` to `now`, a tenth at the most.
fn zoom(before: Option<f32>, now: f32) -> f32 {
    before.filter(|_| sound(now)).map_or(1.0, |before| ((before / 2.0).tan() / (now / 2.0).tan()).clamp(0.9, 1.1))
}

fn sound(angle: f32) -> bool {
    angle > 0.01 && angle < 3.1
}

/// The formats a depth texture with a stencil is read in: the depth, the stencil.
fn planes(format: DXGI_FORMAT) -> Option<[DXGI_FORMAT; 2]> {
    match format {
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => Some([DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS, DXGI_FORMAT_X32_TYPELESS_G8X24_UINT]),
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => Some([DXGI_FORMAT_R24_UNORM_X8_TYPELESS, DXGI_FORMAT_X24_TYPELESS_G8_UINT]),
        _ => None,
    }
}

fn motion(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => Some(DXGI_FORMAT_R16G16_FLOAT),
        DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => Some(DXGI_FORMAT_R32G32_FLOAT),
        _ => None,
    }
}

/// The textures for frames of one size, at home between two frames.
struct Textures {
    size: [u32; 2],
    /// This frame's mark and the last one's, by turns.
    marks: [ID3D12Resource; 2],
    /// The body nearest to where the camera holds the car, and which rows and columns have a mark. Eight words: the mark's box, and the last one's.
    nearest: ID3D12Resource,
    edges: ID3D12Resource,
    field: ID3D12Resource,
}

impl Textures {
    fn new(device: &ID3D12Device, size: [u32; 2]) -> Result<Textures, String> {
        if size.iter().any(|&s| s == 0 || s > LONGEST) {
            return Err(format!("a frame of {size:?} is none it can be found in"));
        }
        // (Such memory comes as zeroes, which is where the shader begins.)
        let one = |size, format| texture(device, &plain(size, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
        let words = DXGI_FORMAT_R32_UINT;
        Ok(Textures {
            size,
            marks: [one(size, words)?, one(size, words)?],
            nearest: one([size[0].max(size[1]), 3], words)?,
            edges: one([8, 1], words)?,
            field: one(size, DXGI_FORMAT_R16G16_FLOAT)?,
        })
    }
}

/// Finds the car, frame after frame. The card is through with it before it goes (the caller's to see to).
pub(super) struct Car {
    signature: ID3D12RootSignature,
    states: Vec<ID3D12PipelineState>,
    views: ID3D12DescriptorHeap,
    step: u32,
    textures: Option<Textures>,
    /// Those of another size, and the frame from which on nobody has them any more.
    gone: Vec<(u32, Textures)>,
    frame: u32,
    /// There is a mark of the frame before, and the angle it was seen at.
    before: bool,
    angle: Option<f32>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Car {}

impl Car {
    pub(super) fn new(device: &ID3D12Device) -> Result<Car, String> {
        // SAFETY: plain creations; programs of ours, with their root signature in them.
        unsafe {
            let signature: ID3D12RootSignature = device.CreateRootSignature(0, CODE[0]).map_err(err("the root signature of the car's mark"))?;
            let state = |code: &[u8]| {
                let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                };
                let made = device.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
                std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
                made.map_err(err("a program of the car's mark"))
            };
            let states = CODE.iter().map(|code| state(code)).collect::<Result<Vec<_>, _>>()?;
            let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
            let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: VIEWS * FRAMES, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 };
            let views = device.CreateDescriptorHeap(&desc).map_err(err("the views of the car's mark"))?;
            let step = device.GetDescriptorHandleIncrementSize(kind);
            Ok(Car { signature, states, views, step, textures: None, gone: Vec::new(), frame: 0, before: false, angle: None })
        }
    }

    /// Records the finding of the car in a frame: the picture that says where it is, at home. The list has other heaps and another program then.
    ///
    /// # Safety
    /// An open list; the frame's textures are at home, and there until it has run.
    pub(super) unsafe fn find(&mut self, device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, of: &Of) -> Result<&ID3D12Resource, String> {
        // SAFETY: plain queries.
        let (depth, moved) = unsafe { (of.depth.GetDesc(), of.motion.GetDesc()) };
        let [depth_as, stencil_as] = planes(depth.Format).ok_or_else(|| format!("a depth of format {} has no stencil", depth.Format.0))?;
        let motion_as = motion(moved.Format).ok_or_else(|| format!("motion of format {}", moved.Format.0))?;
        let motion_size = if of.flags & LARGE_MOTION != 0 { [moved.Width as u32, moved.Height] } else { of.render };
        let holds = |d: &D3D12_RESOURCE_DESC, [width, height]: [u32; 2]| d.Width >= width.into() && d.Height >= height;
        if !holds(&depth, of.render) || !holds(&moved, motion_size) {
            return Err(format!("the frame's textures are smaller than it is drawn ({:?})", of.render));
        }
        self.frame = self.frame.wrapping_add(1);
        self.gone.retain(|(until, _)| *until != self.frame);
        if let Some(old) = self.textures.take_if(|t| t.size != of.render) {
            self.gone.push((self.frame.wrapping_add(FRAMES), old));
        }
        if self.textures.is_none() {
            self.textures = Some(Textures::new(device, of.render)?);
            (self.before, self.angle) = (false, None);
        }
        if of.reset {
            (self.before, self.angle) = (false, None);
        }
        let settings = Settings {
            render: of.render,
            motion_size,
            motion_scale: of.motion_scale,
            vehicle: VEHICLE,
            body: BODY,
            inverted: u32::from(of.flags & INVERTED != 0),
            before: u32::from(self.before),
            unit: unit(of.render),
            zone: 1.0 / of.render[0].max(of.render[1]) as f32,
            zoom: zoom(self.angle, of.angle),
            follow_share: followed(),
            foot_share: on_foot(),
        };
        (self.before, self.angle) = (true, sound(of.angle).then_some(of.angle));
        let t = self.textures.as_ref().ok_or("no textures")?;
        let (now, last) = (&t.marks[(self.frame & 1) as usize], &t.marks[(self.frame & 1 ^ 1) as usize]);
        let at = self.frame % FRAMES * VIEWS * self.step;
        // SAFETY: a heap of ours with room for the views of so many frames, of which the oldest is drawn; live textures of these formats; the list is
        // the caller's.
        unsafe {
            let first = self.views.GetCPUDescriptorHandleForHeapStart().ptr + at as usize;
            let place = |n: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first + (n * self.step) as usize };
            for (n, texture, format, plane) in [(0, of.depth, stencil_as, 1), (1, of.motion, motion_as, 0), (2, of.depth, depth_as, 0), (3, last, DXGI_FORMAT_R32_UINT, 0)] {
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, PlaneSlice: plane, ..Default::default() } },
                };
                device.CreateShaderResourceView(texture, Some(&desc), place(n));
            }
            let written = [now, &t.field, &t.nearest, &t.edges];
            for (n, texture) in (4..).zip(written) {
                device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, None, place(n));
            }
            turn(list, &written, Lie::Home, Lie::Written);
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetComputeRootSignature(&self.signature);
            list.SetComputeRoot32BitConstants(0, WORDS, (&raw const settings).cast(), 0);
            list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.views.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(at) });
            let tiles = of.render.map(|s| s.div_ceil(8));
            let run = |pass: usize, [x, y]: [u32; 2]| {
                list.SetPipelineState(&self.states[pass]);
                list.Dispatch(x, y, 1);
                behind_the_last(list);
            };
            run(NEAREST, tiles);
            run(MARK, tiles);
            for _ in 0..SPREADS {
                run(ROWS, [of.render[1], 1]);
                run(COLUMNS, [of.render[0], 1]);
            }
            for pass in [BOX, UNDER, FIELD] {
                run(pass, tiles);
            }
            turn(list, &written, Lie::Written, Lie::Home);
        }
        Ok(&t.field)
    }
}

/// The next dispatch sees what the last one wrote.
///
/// # Safety
/// An open list.
unsafe fn behind_the_last(list: &ID3D12GraphicsCommandList7) {
    let all = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
    };
    let group = [D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &all } }];
    // SAFETY: the caller's, and a barrier that is there for the call.
    unsafe { list.Barrier(&group) };
}

#[cfg(test)]
#[path = "between_car_tests.rs"]
mod tests;

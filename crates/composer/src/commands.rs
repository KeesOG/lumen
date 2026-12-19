//! A frame's commands to the composer ([`Batch`]: typed, in order) and its answers ([`Reply`]). Each HAL generation
//! carries them its own way: HIDL composer 2.x as a stream of 32-bit words (an opcode in the high 16 bits, the
//! length in words in the low 16, then the arguments; handles beside the words, named by index), written by
//! [`Batch::words`] and read back by [`replies`]; AIDL composer3 as `DisplayCommand` parcelables (crate::composer3).
use binder::hidl::Native;

/// Opcodes (already shifted to the high half).
pub mod op {
    pub const SELECT_DISPLAY: u32 = 0x000 << 16;
    pub const SELECT_LAYER: u32 = 0x001 << 16;
    pub const SET_ERROR: u32 = 0x100 << 16;
    pub const SET_CHANGED_COMPOSITION_TYPES: u32 = 0x101 << 16;
    pub const SET_DISPLAY_REQUESTS: u32 = 0x102 << 16;
    pub const SET_PRESENT_FENCE: u32 = 0x103 << 16;
    pub const SET_RELEASE_FENCES: u32 = 0x104 << 16;
    pub const SET_CLIENT_TARGET: u32 = 0x201 << 16;
    pub const ACCEPT_DISPLAY_CHANGES: u32 = 0x204 << 16;
    pub const PRESENT_DISPLAY: u32 = 0x205 << 16;
    pub const PRESENT_OR_VALIDATE_DISPLAY: u32 = 0x206 << 16;
    pub const SET_LAYER_BUFFER: u32 = 0x301 << 16;
    pub const SET_LAYER_SURFACE_DAMAGE: u32 = 0x302 << 16;
    pub const SET_LAYER_BLEND_MODE: u32 = 0x400 << 16;
    pub const SET_LAYER_COMPOSITION_TYPE: u32 = 0x402 << 16;
    pub const SET_LAYER_DATASPACE: u32 = 0x403 << 16;
    pub const SET_LAYER_DISPLAY_FRAME: u32 = 0x404 << 16;
    pub const SET_LAYER_PLANE_ALPHA: u32 = 0x405 << 16;
    pub const SET_LAYER_SOURCE_CROP: u32 = 0x407 << 16;
    pub const SET_LAYER_TRANSFORM: u32 = 0x408 << 16;
    pub const SET_LAYER_VISIBLE_REGION: u32 = 0x409 << 16;
    pub const SET_LAYER_Z_ORDER: u32 = 0x40a << 16;
    pub const SET_PRESENT_OR_VALIDATE_DISPLAY_RESULT: u32 = 0x40b << 16;
}

/// `HandleIndex`: no handle, or the one already in the slot.
pub const NO_HANDLE: u32 = -1i32 as u32;
pub const CACHED: u32 = -2i32 as u32;

pub const COMPOSITION_CLIENT: u32 = 1;
pub const COMPOSITION_DEVICE: u32 = 2;
pub const BLEND_NONE: u32 = 1;

/// A buffer for a slot: sent, or the slot's cached one.
pub enum SlotBuffer<'a> {
    Send(&'a Native),
    Cached,
}

/// One command, on the display (and the layer selected before it).
#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    Display(u64),
    Layer(u64),
    /// The selected layer's buffer: slot, buffer handle (index, [`NO_HANDLE`] or [`CACHED`]), fence handle.
    LayerBuffer {
        slot: u32,
        buffer: u32,
        fence: u32,
    },
    Damage(Vec<[i32; 4]>),
    Composition(u32),
    Blend(u32),
    Frame([i32; 4]),
    Crop([f32; 4]),
    Visible(Vec<[i32; 4]>),
    Alpha(f32),
    Z(u32),
    Transform(u32),
    Dataspace(u32),
    ClientTarget {
        slot: u32,
        buffer: u32,
        fence: u32,
        dataspace: u32,
    },
    Accept,
    Present,
    PresentOrValidate,
}

/// One batch of commands and the handles they name.
#[derive(Default)]
pub struct Batch {
    pub cmds: Vec<Cmd>,
    pub handles: Vec<Native>,
}

impl Batch {
    fn handle(&mut self, h: Option<Native>) -> u32 {
        match h {
            Some(h) => {
                self.handles.push(h);
                self.handles.len() as u32 - 1
            }
            None => NO_HANDLE,
        }
    }

    fn buffer(&mut self, b: SlotBuffer) -> u32 {
        match b {
            SlotBuffer::Send(h) => self.handle(Some(h.clone())),
            SlotBuffer::Cached => CACHED,
        }
    }

    fn fence(&mut self, fd: i32) -> u32 {
        self.handle((fd >= 0).then(|| Native { fds: vec![fd], ints: vec![] }))
    }

    /// The handle a command names (none for [`NO_HANDLE`] and [`CACHED`]).
    pub fn named(&self, index: u32) -> Option<&Native> {
        self.handles.get(index as usize)
    }

    pub fn display(&mut self, d: u64) {
        self.cmds.push(Cmd::Display(d));
    }
    pub fn layer(&mut self, l: u64) {
        self.cmds.push(Cmd::Layer(l));
    }
    /// The selected layer's buffer: `slot`, the buffer (sent once per slot), its acquire fence (-1: none; the fd
    /// stays the caller's until the batch is sent).
    pub fn layer_buffer(&mut self, slot: u32, b: SlotBuffer, acquire: i32) {
        let (buffer, fence) = (self.buffer(b), self.fence(acquire));
        self.cmds.push(Cmd::LayerBuffer { slot, buffer, fence });
    }
    pub fn damage(&mut self, rects: &[[i32; 4]]) {
        self.cmds.push(Cmd::Damage(rects.to_vec()));
    }
    pub fn composition(&mut self, kind: u32) {
        self.cmds.push(Cmd::Composition(kind));
    }
    pub fn blend(&mut self, mode: u32) {
        self.cmds.push(Cmd::Blend(mode));
    }
    pub fn frame(&mut self, r: [i32; 4]) {
        self.cmds.push(Cmd::Frame(r));
    }
    pub fn crop(&mut self, r: [f32; 4]) {
        self.cmds.push(Cmd::Crop(r));
    }
    pub fn visible(&mut self, rects: &[[i32; 4]]) {
        self.cmds.push(Cmd::Visible(rects.to_vec()));
    }
    pub fn alpha(&mut self, a: f32) {
        self.cmds.push(Cmd::Alpha(a));
    }
    pub fn z(&mut self, z: u32) {
        self.cmds.push(Cmd::Z(z));
    }
    pub fn transform(&mut self, t: u32) {
        self.cmds.push(Cmd::Transform(t));
    }
    pub fn dataspace(&mut self, d: u32) {
        self.cmds.push(Cmd::Dataspace(d));
    }
    /// The display's client target (what the composer shows for CLIENT layers): no damage given (all of it).
    pub fn client_target(&mut self, slot: u32, b: SlotBuffer, acquire: i32, dataspace: u32) {
        let (buffer, fence) = (self.buffer(b), self.fence(acquire));
        self.cmds.push(Cmd::ClientTarget { slot, buffer, fence, dataspace });
    }
    pub fn accept(&mut self) {
        self.cmds.push(Cmd::Accept);
    }
    pub fn present(&mut self) {
        self.cmds.push(Cmd::Present);
    }
    pub fn present_or_validate(&mut self) {
        self.cmds.push(Cmd::PresentOrValidate);
    }

    /// The HIDL command stream.
    pub fn words(&self) -> Vec<u32> {
        let mut w = vec![];
        let mut put = |op: u32, args: &[u32]| {
            w.push(op | args.len() as u32);
            w.extend_from_slice(args);
        };
        let rects = |r: &[[i32; 4]]| -> Vec<u32> { r.iter().flatten().map(|&v| v as u32).collect() };
        for c in &self.cmds {
            match c {
                Cmd::Display(d) => put(op::SELECT_DISPLAY, &[*d as u32, (d >> 32) as u32]),
                Cmd::Layer(l) => put(op::SELECT_LAYER, &[*l as u32, (l >> 32) as u32]),
                Cmd::LayerBuffer { slot, buffer, fence } => put(op::SET_LAYER_BUFFER, &[*slot, *buffer, *fence]),
                Cmd::Damage(r) => put(op::SET_LAYER_SURFACE_DAMAGE, &rects(r)),
                Cmd::Composition(k) => put(op::SET_LAYER_COMPOSITION_TYPE, &[*k]),
                Cmd::Blend(m) => put(op::SET_LAYER_BLEND_MODE, &[*m]),
                Cmd::Frame(r) => put(op::SET_LAYER_DISPLAY_FRAME, &r.map(|v| v as u32)),
                Cmd::Crop(r) => put(op::SET_LAYER_SOURCE_CROP, &r.map(f32::to_bits)),
                Cmd::Visible(r) => put(op::SET_LAYER_VISIBLE_REGION, &rects(r)),
                Cmd::Alpha(a) => put(op::SET_LAYER_PLANE_ALPHA, &[a.to_bits()]),
                Cmd::Z(z) => put(op::SET_LAYER_Z_ORDER, &[*z]),
                Cmd::Transform(t) => put(op::SET_LAYER_TRANSFORM, &[*t]),
                Cmd::Dataspace(d) => put(op::SET_LAYER_DATASPACE, &[*d]),
                Cmd::ClientTarget { slot, buffer, fence, dataspace } => {
                    put(op::SET_CLIENT_TARGET, &[*slot, *buffer, *fence, *dataspace])
                }
                Cmd::Accept => put(op::ACCEPT_DISPLAY_CHANGES, &[]),
                Cmd::Present => put(op::PRESENT_DISPLAY, &[]),
                Cmd::PresentOrValidate => put(op::PRESENT_OR_VALIDATE_DISPLAY, &[]),
            }
        }
        w
    }
}

/// What the composer wrote back.
#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    /// The command at `at` (HIDL: its word; AIDL: its `DisplayCommand`) failed with `code`.
    Error {
        at: u32,
        code: i32,
    },
    /// Layers whose composition the composer changed: (layer, new type).
    Changed(Vec<(u64, u32)>),
    /// The present fence: an index into the batch output's handles.
    PresentFence(u32),
    /// Release fences of the buffers shown before: (layer, handle index).
    ReleaseFences(Vec<(u64, u32)>),
    /// 1: presented directly, 0: validated instead.
    PresentOrValidate(u32),
    Other(u32),
}

fn id(lo: u32, hi: u32) -> u64 {
    lo as u64 | (hi as u64) << 32
}

/// The composer's output words as replies (a truncated last command is dropped).
pub fn replies(words: &[u32]) -> Vec<Reply> {
    let mut out = vec![];
    let mut at = 0;
    while let Some(&head) = words.get(at) {
        let len = (head & 0xffff) as usize;
        let Some(body) = words.get(at + 1..at + 1 + len) else { break };
        at += 1 + len; // ≤ words.len(): `body` was in range
        let triples = || body.as_chunks::<3>().0.iter().map(|t| (id(t[0], t[1]), t[2])).collect();
        out.push(match (head & 0xffff_0000, body) {
            (op::SET_ERROR, [at, code, ..]) => Reply::Error { at: *at, code: *code as i32 },
            (op::SET_CHANGED_COMPOSITION_TYPES, _) => Reply::Changed(triples()),
            (op::SET_PRESENT_FENCE, [i, ..]) => Reply::PresentFence(*i),
            (op::SET_RELEASE_FENCES, _) => Reply::ReleaseFences(triples()),
            (op::SET_PRESENT_OR_VALIDATE_DISPLAY_RESULT, [r, ..]) => Reply::PresentOrValidate(*r),
            (o, _) => Reply::Other(o >> 16),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_batch() {
        let buf = Native { fds: vec![10, 11], ints: vec![1] };
        let mut b = Batch::default();
        b.display(0x1_0000_0002);
        b.layer(5);
        b.layer_buffer(1, SlotBuffer::Send(&buf), 7);
        b.damage(&[[0, 0, 720, 1600]]);
        b.present_or_validate();
        assert_eq!(
            b.words(),
            [0x0000_0002, 2, 1, 0x0001_0002, 5, 0, 0x0301_0003, 1, 0, 1, 0x0302_0004, 0, 0, 720, 1600, 0x0206_0000]
        );
        assert_eq!(b.handles, [buf, Native { fds: vec![7], ints: vec![] }]);
        let mut c = Batch::default();
        c.layer_buffer(1, SlotBuffer::Cached, -1);
        assert_eq!(c.words(), [0x0301_0003, 1, CACHED, NO_HANDLE]);
    }

    /// docs/AUDIT.md N2: the reply words come from the vendor's composer process.
    #[test]
    fn broken_replies_return() {
        let w: [u32; 9] = [0x0100_0002, 4, -2i32 as u32, 0x0101_0003, 5, 0, COMPOSITION_CLIENT, 0x0103_0001, 0];
        let bytes: Vec<u8> = w.iter().flat_map(|v| v.to_le_bytes()).collect();
        broken::Rng(0x6877_6331).run(&bytes, 20_000, |b| {
            let words: Vec<u32> = b.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
            assert!(replies(&words).len() <= words.len());
        });
    }

    #[test]
    fn replies_are_read_and_truncation_dropped() {
        let w = [
            0x0100_0002,
            4,
            -2i32 as u32,
            0x0101_0003,
            5,
            0,
            COMPOSITION_CLIENT,
            0x0103_0001,
            0,
            0x0104_0003,
            5,
            0,
            1,
            0x040b_0001,
            1,
            0x0102_0002,
            0,
            0,
            0x0103_0005,
            0,
        ];
        assert_eq!(
            replies(&w),
            [
                Reply::Error { at: 4, code: -2 },
                Reply::Changed(vec![(5, COMPOSITION_CLIENT)]),
                Reply::PresentFence(0),
                Reply::ReleaseFences(vec![(5, 1)]),
                Reply::PresentOrValidate(1),
                Reply::Other(0x102),
            ]
        );
    }
}

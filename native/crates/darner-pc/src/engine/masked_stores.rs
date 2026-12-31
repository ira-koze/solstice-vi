//! `SOLSTICE_MASKED_STORES` / `DARNER_MASKED_STORES` / `LARP_MASKED_STORES` (on; `0` leaves the engine as it is):
//! two hot loops of every frame store plainly on AMD Zen 1–Zen 4 processors (`family 0x17 | 0x19`, including our
//! Ryzen 7 7800X3D) where 32-bit masked stores (`vpmaskmovd`) are microcoded at 42–44 uops / 12 cycles vs 1–2 cycles
//! for plain AVX2 stores (`vmovdqu`). On every other processor nothing is compared and nothing is changed.
//!
//! - [`BATCHES`] (`+0x25D_8888`): per-batch GPU cull list fill (EngineHook `dfd0ad8`, GPL-3.0-or-later).
//! - [`LAMPS`] (`+0x16C_892E`): per-lamp depth-slice first/last fill inside the lighting recording job (Tequila, GPL-3.0-or-later).

struct Site {
    at: usize,
    bytes: &'static [u8],
}

struct Loop {
    what: &'static str,
    title: Site,
    begins: usize,
    ours: &'static [u8],
}

const BATCHES: Loop = Loop {
    what: "the lists of batches, stored without a mask",
    title: Site {
        at: 0x25D_8888,
        bytes: &[
            0x44, 0x89, 0xE1, // mov ecx, r12d: how many
            0xC5, 0xFE, 0x6F, 0x7C, 0x24, 0x70, // vmovdqu ymm7, [rsp+0x70]: the sign bits
            0xC4, 0xE2, 0x7D, 0x22, 0x25, 0x66, 0xAF, 0x96, 0x03, // vpmovsxbq ymm4, 0 to 3
            0xC4, 0xE2, 0x7D, 0x22, 0x2D, 0x61, 0xAF, 0x96, 0x03, // vpmovsxbq ymm5, 4 to 7
            0xC4, 0x41, 0x3D, 0x76, 0xC0, // vpcmpeqd ymm8, ymm8, ymm8
            0x4C, 0x8D, 0x41, 0xFF, // lea r8, [rcx-1]
            0x48, 0x8D, 0x51, 0x07, // lea rdx, [rcx+7]
            0xC4, 0xC1, 0xF9, 0x6E, 0xC0, // vmovq xmm0, r8
            0x48, 0x83, 0xE2, 0xF8, // and rdx, -8
            0xC4, 0xE2, 0x7D, 0x59, 0xC8, // vpbroadcastq ymm1, xmm0
            0xC5, 0xF9, 0x6E, 0xC0, // vmovd xmm0, eax: the value
            0x31, 0xC0, // xor eax, eax
            0xC4, 0xE2, 0x7D, 0x58, 0xC0, // vpbroadcastd ymm0, xmm0
            0xC5, 0xF5, 0xEF, 0xCF, // vpxor ymm1, ymm1, ymm7
            // The loop: which of eight places lie before the end.
            0xC4, 0xE1, 0xF9, 0x6E, 0xD0, // vmovq xmm2, rax
            0xC4, 0xE2, 0x7D, 0x59, 0xD2, // vpbroadcastq ymm2, xmm2
            0xC5, 0xED, 0xEB, 0xDC, // vpor ymm3, ymm2, ymm4
            0xC5, 0xED, 0xEB, 0xD5, // vpor ymm2, ymm2, ymm5
            0xC5, 0xED, 0xEF, 0xD7, // vpxor ymm2, ymm2, ymm7
            0xC5, 0xE5, 0xEF, 0xDF, // vpxor ymm3, ymm3, ymm7
            0xC4, 0xE2, 0x6D, 0x37, 0xD1, // vpcmpgtq ymm2, ymm2, ymm1
            0xC4, 0xE2, 0x65, 0x37, 0xD9, // vpcmpgtq ymm3, ymm3, ymm1
            0xC5, 0xE5, 0x6B, 0xD2, // vpackssdw ymm2, ymm3, ymm2
            0xC5, 0xBD, 0xEF, 0xD2, // vpxor ymm2, ymm8, ymm2
            0xC4, 0xE3, 0x7D, 0x39, 0xD3, 0x01, // vextracti128 xmm3, ymm2, 1
            0xC5, 0xE9, 0x6B, 0xD3, // vpackssdw xmm2, xmm2, xmm3
            0xC5, 0xF9, 0x70, 0xD2, 0xD8, // vpshufd xmm2, xmm2, 0xD8
            0xC4, 0xE2, 0x7D, 0x33, 0xD2, // vpmovzxwd ymm2, xmm2
            0xC5, 0xED, 0x72, 0xF2, 0x1F, // vpslld ymm2, ymm2, 31
            0xC4, 0xC2, 0x6D, 0x8E, 0x04, 0x86, // vpmaskmovd [r14+rax*4], ymm2, ymm0
            0x48, 0x83, 0xC0, 0x08, // add rax, 8
            0x48, 0x39, 0xC2, // cmp rdx, rax
            0x75, 0xAC, // jne the loop
            // The way out, past the arm that has nothing to write.
            0xEB, 0x02, // jmp +2
            0x31, 0xC9, // xor ecx, ecx
        ],
    },
    begins: 69,
    ours: &[
        0x48, 0x89, 0xCA, // mov rdx, rcx
        0x48, 0x83, 0xE2, 0xF8, // and rdx, -8
        0x74, 0x0F, // je the rest
        0xC4, 0xC1, 0x7E, 0x7F, 0x04, 0x86, // eight: vmovdqu [r14+rax*4], ymm0
        0x48, 0x83, 0xC0, 0x08, // add rax, 8
        0x48, 0x39, 0xD0, // cmp rax, rdx
        0x75, 0xF1, // jne eight
        0x48, 0x39, 0xC8, // the rest: cmp rax, rcx
        0x74, 0x3B, // je the end
        0xC4, 0xC1, 0x79, 0x7E, 0x04, 0x86, // one: vmovd [r14+rax*4], xmm0
        0x48, 0xFF, 0xC0, // inc rax
        0x48, 0x39, 0xC8, // cmp rax, rcx
        0x75, 0xF2, // jne one
        0xEB, 0x2B, // jmp the end
        0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
    ],
};

const LAMPS: Loop = Loop {
    what: "the lamps of each slice of the depth, stored without a mask",
    title: Site {
        at: 0x16C_892E,
        bytes: &[
            0x45, 0x31, 0xC0, // xor r8d, r8d
            0x48, 0x29, 0xD1, // sub rcx, rdx: the last slice less the first
            0xC4, 0xE1, 0xF9, 0x6E, 0xC1, // vmovq xmm0, rcx
            0x48, 0x8D, 0x41, 0x08, // lea rax, [rcx+8]
            0x48, 0x8D, 0x8C, 0x95, 0x80, 0x0F, 0x00, 0x00, // lea rcx, [rbp+rdx*4+0xF80]: the last lamps
            0x48, 0x8D, 0x54, 0x95, 0x80, // lea rdx, [rbp+rdx*4-0x80]: the first lamps
            0x48, 0x83, 0xE0, 0xF8, // and rax, -8
            0xC4, 0xE2, 0x7D, 0x59, 0xC8, // vpbroadcastq ymm1, xmm0
            0xC4, 0xC1, 0x79, 0x6E, 0xC5, // vmovd xmm0, r13d: the lamp
            0xC5, 0x9D, 0xEF, 0xC9, // vpxor ymm1, ymm12, ymm1
            0xC4, 0xE2, 0x7D, 0x58, 0xC0, // vpbroadcastd ymm0, xmm0
            // The loop: which of eight slices lie before the end.
            0xC4, 0xC1, 0xF9, 0x6E, 0xD0, // vmovq xmm2, r8
            0xC4, 0xE2, 0x7D, 0x59, 0xD2, // vpbroadcastq ymm2, xmm2
            0xC5, 0xED, 0xEB, 0xDC, // vpor ymm3, ymm2, ymm4
            0xC5, 0xED, 0xEB, 0xD5, // vpor ymm2, ymm2, ymm5
            0xC5, 0x9D, 0xEF, 0xD2, // vpxor ymm2, ymm12, ymm2
            0xC5, 0x9D, 0xEF, 0xDB, // vpxor ymm3, ymm12, ymm3
            0xC4, 0xE2, 0x6D, 0x37, 0xD1, // vpcmpgtq ymm2, ymm2, ymm1
            0xC4, 0xE2, 0x65, 0x37, 0xD9, // vpcmpgtq ymm3, ymm3, ymm1
            0xC5, 0xE5, 0x6B, 0xD2, // vpackssdw ymm2, ymm3, ymm2
            0xC5, 0x95, 0xEF, 0xD2, // vpxor ymm2, ymm13, ymm2
            0xC4, 0xE3, 0x7D, 0x39, 0xD3, 0x01, // vextracti128 xmm3, ymm2, 1
            0xC5, 0xE9, 0x6B, 0xD3, // vpackssdw xmm2, xmm2, xmm3
            0xC5, 0xF9, 0x70, 0xD2, 0xD8, // vpshufd xmm2, xmm2, 0xD8
            0xC4, 0xE2, 0x7D, 0x33, 0xD2, // vpmovzxwd ymm2, xmm2
            0xC5, 0xED, 0x72, 0xF2, 0x1F, // vpslld ymm2, ymm2, 31
            0xC4, 0xA2, 0x6D, 0x8C, 0x1C, 0x82, // vpmaskmovd ymm3, ymm2, [rdx+r8*4]
            0xC4, 0xE2, 0x65, 0x39, 0xD8, // vpminsd ymm3, ymm3, ymm0
            0xC4, 0xA2, 0x6D, 0x8E, 0x1C, 0x82, // vpmaskmovd [rdx+r8*4], ymm2, ymm3
            0xC4, 0xA2, 0x6D, 0x8C, 0x1C, 0x81, // vpmaskmovd ymm3, ymm2, [rcx+r8*4]
            0xC4, 0xE2, 0x65, 0x3D, 0xD8, // vpmaxsd ymm3, ymm3, ymm0
            0xC4, 0xA2, 0x6D, 0x8E, 0x1C, 0x81, // vpmaskmovd [rcx+r8*4], ymm2, ymm3
            0x49, 0x83, 0xC0, 0x08, // add r8, 8
            0x4C, 0x39, 0xC0, // cmp rax, r8
            0x75, 0x90, // jne the loop
        ],
    },
    begins: 0,
    ours: &[
        0x45, 0x31, 0xC0, // xor r8d, r8d
        0x48, 0x29, 0xD1, // sub rcx, rdx
        0x49, 0x89, 0xC9, // mov r9, rcx: how many slices less one
        0x48, 0x8D, 0x8C, 0x95, 0x80, 0x0F, 0x00, 0x00, // lea rcx, [rbp+rdx*4+0xF80]
        0x48, 0x8D, 0x54, 0x95, 0x80, // lea rdx, [rbp+rdx*4-0x80]
        0xC4, 0xC1, 0x79, 0x6E, 0xC5, // vmovd xmm0, r13d
        0xC4, 0xE2, 0x7D, 0x58, 0xC0, // vpbroadcastd ymm0, xmm0
        0x49, 0x83, 0xE9, 0x07, // sub r9, 7: where the last eight begin
        0x72, 0x40, // jb fewer
        0xC4, 0xA2, 0x7D, 0x39, 0x0C, 0x8A, // vpminsd ymm1, ymm0, [rdx+r9*4]
        0xC4, 0xA2, 0x7D, 0x3D, 0x14, 0x89, // vpmaxsd ymm2, ymm0, [rcx+r9*4]
        0x4D, 0x39, 0xC8, // cmp r8, r9
        0x73, 0x21, // jae the last
        0xC4, 0xA2, 0x7D, 0x39, 0x1C, 0x82, // eight: vpminsd ymm3, ymm0, [rdx+r8*4]
        0xC4, 0xA1, 0x7E, 0x7F, 0x1C, 0x82, // vmovdqu [rdx+r8*4], ymm3
        0xC4, 0xA2, 0x7D, 0x3D, 0x1C, 0x81, // vpmaxsd ymm3, ymm0, [rcx+r8*4]
        0xC4, 0xA1, 0x7E, 0x7F, 0x1C, 0x81, // vmovdqu [rcx+r8*4], ymm3
        0x49, 0x83, 0xC0, 0x08, // add r8, 8
        0x4D, 0x39, 0xC8, // cmp r8, r9
        0x72, 0xDF, // jb eight
        0xC4, 0xA1, 0x7E, 0x7F, 0x0C, 0x8A, // the last: vmovdqu [rdx+r9*4], ymm1
        0xC4, 0xA1, 0x7E, 0x7F, 0x14, 0x89, // vmovdqu [rcx+r9*4], ymm2
        0xEB, 0x3D, // jmp the end
        0x49, 0x83, 0xC1, 0x08, // fewer: add r9, 8: how many
        0xC4, 0xA1, 0x79, 0x6E, 0x1C, 0x82, // one: vmovd xmm3, [rdx+r8*4]
        0xC4, 0xE2, 0x61, 0x39, 0xD8, // vpminsd xmm3, xmm3, xmm0
        0xC4, 0xA1, 0x79, 0x7E, 0x1C, 0x82, // vmovd [rdx+r8*4], xmm3
        0xC4, 0xA1, 0x79, 0x6E, 0x1C, 0x81, // vmovd xmm3, [rcx+r8*4]
        0xC4, 0xE2, 0x61, 0x3D, 0xD8, // vpmaxsd xmm3, xmm3, xmm0
        0xC4, 0xA1, 0x79, 0x7E, 0x1C, 0x81, // vmovd [rcx+r8*4], xmm3
        0x49, 0xFF, 0xC0, // inc r8
        0x4D, 0x39, 0xC8, // cmp r8, r9
        0x72, 0xD6, // jb one
        0xEB, 0x0D, // jmp the end
        0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
    ],
};

/// Whether a processor is slow at stores through a mask: AMD's families 17h (Zen to Zen 2) and 19h (Zen 3 to Zen 4). `signature`: EAX of leaf 1.
fn slow(maker: [u8; 12], signature: u32) -> bool {
    let family = match signature >> 8 & 0xF {
        0xF => 0xF + (signature >> 20 & 0xFF),
        family => family,
    };
    maker == *b"AuthenticAMD" && matches!(family, 0x17 | 0x19)
}

fn slow_here() -> bool {
    let said = std::arch::x86_64::__cpuid(0);
    let mut maker = [0; 12];
    for (to, word) in maker.as_chunks_mut::<4>().0.iter_mut().zip([said.ebx, said.edx, said.ecx]) {
        *to = word.to_le_bytes();
    }
    said.eax >= 1 && slow(maker, std::arch::x86_64::__cpuid(1).eax)
}

fn switch_enabled() -> bool {
    super::enabled_any(&["SOLSTICE_MASKED_STORES", "DARNER_MASKED_STORES", "LARP_MASKED_STORES"])
}

/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
pub(super) unsafe fn install(base: usize) {
    // SAFETY: by contract.
    unsafe { install_for(base, slow_here()) };
}

unsafe fn install_for(base: usize, slow: bool) {
    if !slow {
        return;
    }
    if !switch_enabled() {
        tracing::info!("the engine: masked stores stay as before (SOLSTICE_MASKED_STORES=0)");
        return;
    }
    for one in [&BATCHES, &LAMPS] {
        // SAFETY: by contract.
        match unsafe { put(base, one) } {
            Ok(()) => tracing::info!("the engine: {} (AMD Zen 1-4 masked-store fix)", one.what),
            Err(why) => tracing::warn!(why, "the engine: {} left as before", one.what),
        }
    }
}

unsafe fn put(base: usize, one: &Loop) -> Result<(), String> {
    // SAFETY: by contract; whole setup + loop is compared before replacing whole instructions.
    let actual = unsafe { std::slice::from_raw_parts((base + one.title.at) as *const u8, one.title.bytes.len()) };
    if actual != one.title.bytes {
        return Err(format!("title+{:#x} is not the code read for {}", one.title.at, one.what));
    }
    let old = &one.title.bytes[one.begins..][..one.ours.len()];
    // SAFETY: bytes were verified above and again by `darner_loader::patch`.
    unsafe { darner_loader::patch(base + one.title.at + one.begins, old, one.ours) }.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
    };

    const RCX: usize = 1;
    const RDX: usize = 2;
    const RBP: usize = 5;
    const R10: usize = 10;
    const R11: usize = 11;
    const R12: usize = 12;
    const R13: usize = 13;
    const R14: usize = 14;
    const R15: usize = 15;
    const SIGN: [u64; 4] = [1 << 63; 4];
    const GUARD: u32 = 0xA5A5_5A5A;

    struct Image {
        base: usize,
    }

    impl Image {
        fn new(sites: &[&Site]) -> Self {
            const SPAN: usize = 0x600_0000;
            // SAFETY: reserve an isolated 96 MiB virtual range for synthetic RVAs and commit only touched pages.
            let base = unsafe { VirtualAlloc(std::ptr::null(), SPAN, MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
            assert!(base != 0, "VirtualAlloc(MEM_RESERVE) failed");
            let img = Self { base };
            for site in sites {
                img.write(site.at, site.bytes);
            }
            img
        }

        fn write(&self, rva: usize, bytes: &[u8]) {
            let start = (self.base + rva) & !0xFFF;
            let end = (self.base + rva + bytes.len() + 0xFFF) & !0xFFF;
            // SAFETY: commits pages within our reserved virtual span.
            let p = unsafe { VirtualAlloc(start as *const _, end - start, MEM_COMMIT, PAGE_EXECUTE_READWRITE) };
            assert!(!p.is_null(), "VirtualAlloc(MEM_COMMIT) failed");
            // SAFETY: committed writable pages inside our synthetic image.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (self.base + rva) as *mut u8, bytes.len()) };
        }

        fn read(&self, rva: usize, len: usize) -> Vec<u8> {
            // SAFETY: readable committed bytes inside our synthetic image.
            unsafe { std::slice::from_raw_parts((self.base + rva) as *const u8, len) }.to_vec()
        }
    }

    impl Drop for Image {
        fn drop(&mut self) {
            // SAFETY: releases the reserved region created in `Image::new`.
            unsafe { VirtualFree(self.base as *mut _, 0, MEM_RELEASE) };
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Registers {
        ymm: [[u64; 4]; 16],
        gpr: [u64; 16],
    }

    impl Registers {
        fn marked() -> Self {
            Self {
                ymm: std::array::from_fn(|n| std::array::from_fn(|k| 0x0123_4567_89AB_CDEF ^ ((n * 4 + k) as u64 * 0x0101_0101_0101_0101))),
                gpr: std::array::from_fn(|n| 0xFEDC_BA98_7654_3210 ^ (n as u64 * 0x1111_1111_1111_1111)),
            }
        }

        fn others(&self, than: &Self) -> Vec<String> {
            let gpr = (0..16).filter(|&n| self.gpr[n] != than.gpr[n]).map(|n| format!("r{n}"));
            gpr.chain((0..16).filter(|&n| self.ymm[n] != than.ymm[n]).map(|n| format!("ymm{n}"))).collect()
        }
    }

    unsafe fn run(at: usize, with: &Registers) -> Registers {
        let mut state = *with;
        // SAFETY: synthetic RWX loop ending in `ret`, registers saved/restored.
        unsafe {
            std::arch::asm!(
                "push rbx",
                "push rbp",
                "sub rsp, 0xC0",
                "mov [rsp + 0xA0], rax",
                "mov [rsp + 0xA8], rcx",
                "vpcmpeqd ymm0, ymm0, ymm0",
                "vpsllq ymm0, ymm0, 63",
                "vmovdqu [rsp + 0x68], ymm0",
                ".irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15",
                "vmovdqu ymm\\n, [rax + 32 * \\n]",
                ".endr",
                "mov rbx, [rax + 512 + 8 * 3]",
                "mov rbp, [rax + 512 + 8 * 5]",
                "mov rsi, [rax + 512 + 8 * 6]",
                "mov rdi, [rax + 512 + 8 * 7]",
                ".irp n, 8, 9, 10, 11, 12, 13, 14, 15",
                "mov r\\n, [rax + 512 + 8 * \\n]",
                ".endr",
                "2:",
                "mov rcx, r10",
                "mov rdx, r11",
                "mov eax, r13d",
                "call qword ptr [rsp + 0xA8]",
                "dec r15",
                "jnz 2b",
                "mov [rsp + 0xB0], rax",
                "mov rax, [rsp + 0xA0]",
                "mov [rax + 512 + 8 * 1], rcx",
                "mov [rax + 512 + 8 * 2], rdx",
                "mov [rax + 512 + 8 * 3], rbx",
                "mov [rax + 512 + 8 * 5], rbp",
                "mov [rax + 512 + 8 * 6], rsi",
                "mov [rax + 512 + 8 * 7], rdi",
                ".irp n, 8, 9, 10, 11, 12, 13, 14, 15",
                "mov [rax + 512 + 8 * \\n], r\\n",
                ".endr",
                "mov rcx, [rsp + 0xB0]",
                "mov [rax + 512], rcx",
                ".irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15",
                "vmovdqu [rax + 32 * \\n], ymm\\n",
                ".endr",
                "vzeroupper",
                "add rsp, 0xC0",
                "pop rbp",
                "pop rbx",
                inout("rax") &raw mut state => _,
                inout("rcx") at => _,
                out("rdx") _, out("rsi") _, out("rdi") _, out("r8") _, out("r9") _, out("r10") _, out("r11") _,
                out("r12") _, out("r13") _, out("r14") _, out("r15") _,
                out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _, out("xmm6") _, out("xmm7") _,
                out("xmm8") _, out("xmm9") _, out("xmm10") _, out("xmm11") _, out("xmm12") _, out("xmm13") _, out("xmm14") _, out("xmm15") _,
            );
        }
        state
    }

    fn image() -> Image {
        let image = Image::new(&[&BATCHES.title, &LAMPS.title]);
        image.write(0x5F4_3800, &[0, 1, 2, 3, 4, 5, 6, 7]);
        for one in [&BATCHES, &LAMPS] {
            image.write(one.title.at + one.title.bytes.len(), &[0xC3]);
        }
        image
    }

    fn changed() -> Image {
        let image = image();
        for one in [&BATCHES, &LAMPS] {
            // SAFETY: synthetic image.
            unsafe { put(image.base, one) }.unwrap();
        }
        image
    }

    fn batches(base: usize, to: usize, many: u32, value: u32, turns: u64) -> Registers {
        let mut with = Registers::marked();
        (with.gpr[R12], with.gpr[R13], with.gpr[R14], with.gpr[R15]) = (many.into(), value.into(), to as u64, turns);
        // SAFETY: synthetic RWX loop.
        unsafe { run(base + BATCHES.title.at, &with) }
    }

    fn lamps(base: usize, frame: usize, slices: (u32, u32), lamp: u32, turns: u64) -> Registers {
        let mut with = Registers::marked();
        (with.ymm[4], with.ymm[5], with.ymm[12], with.ymm[13]) = ([0, 1, 2, 3], [4, 5, 6, 7], SIGN, [!0; 4]);
        (with.gpr[R10], with.gpr[R11], with.gpr[RBP]) = (slices.1.into(), slices.0.into(), frame as u64);
        (with.gpr[R13], with.gpr[R15]) = (lamp.into(), turns);
        // SAFETY: synthetic RWX loop.
        unsafe { run(base + LAMPS.title.at, &with) }
    }

    fn only_these_differ(a: &Registers, b: &Registers, allowed: &[&str], at: &str) {
        let others = a.others(b);
        assert!(others.iter().all(|name| allowed.contains(&name.as_str())), "{at}: {others:?}");
    }

    #[test]
    fn only_zen_to_zen_4_are_slow_at_it() {
        let amd = *b"AuthenticAMD";
        for zen in [0x0080_0F11, 0x0087_0F10, 0x0089_0F02, 0x00A2_0F12, 0x00A6_0F12] {
            assert!(slow(amd, zen), "{zen:#x}");
            assert!(!slow(*b"GenuineIntel", zen) && !slow(*b"HygonGenuine", zen), "{zen:#x}");
        }
        for other in [0x00B4_0F40, 0x00B7_0F00, 0x0066_0F01, 0x0009_0672] {
            assert!(!slow(amd, other), "{other:#x}");
        }
        assert!(!slow(*b"GenuineIntel", 0x0009_0672));
    }

    fn leads(code: &[u8], at: usize) -> usize {
        (at + 2).wrapping_add_signed((code[at + 1] as i8).into())
    }

    #[test]
    fn the_loops_begin_and_end_where_ours_do() {
        for (one, from, to, out) in [(&BATCHES, 69, 153, &[27usize, 43][..]), (&LAMPS, 51, 163, &[100, 148])] {
            assert_eq!(leads(one.title.bytes, to - 2), from, "{}: loop ends in its own branch", one.what);
            assert!(one.begins <= from && one.begins + one.ours.len() <= to, "{}", one.what);
            let behind = one.title.bytes.len() - one.begins;
            for &at in out {
                assert!(matches!(one.ours[at], 0x73 | 0x74 | 0xEB), "{}: +{at}", one.what);
                assert_eq!(leads(one.ours, at), behind, "{}: +{at}", one.what);
            }
            let code = one.ours.iter().rposition(|&b| b != 0xCC).unwrap() + 1;
            assert_eq!(code, out[out.len() - 1] + 2, "{}", one.what);
        }
    }

    #[test]
    fn a_list_of_batches_is_the_same_without_a_mask() {
        let (title, ours) = (image(), changed());
        for many in (1..=128u32).chain([511, 512, 513, 1024, 4096]) {
            for shift in [0usize, 4, 8, 12, 28, 1, 7] {
                let value = 0x8000_0001 ^ many.wrapping_mul(0x9E37_79B9);
                let filled = |base: usize| {
                    let mut words = vec![GUARD; many as usize + 64];
                    let to = (words.as_mut_ptr() as usize + 64).next_multiple_of(64) + shift;
                    let from = to - words.as_ptr() as usize;
                    let after = batches(base, to, many, value, 1);
                    assert_eq!((after.gpr[RCX], after.gpr[R14]), (many.into(), to as u64));
                    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                    let end = from + many as usize * 4;
                    assert!(bytes[from..end].chunks_exact(4).all(|w| w == value.to_le_bytes()), "{many} at {shift}");
                    let guard: Vec<u8> = GUARD.to_le_bytes().repeat(words.len());
                    assert!(bytes[..from] == guard[..from] && bytes[end..] == guard[end..], "{many} at {shift}");
                    Registers { gpr: std::array::from_fn(|n| if n == R14 { 0 } else { after.gpr[n] }), ..after }
                };
                only_these_differ(&filled(title.base), &filled(ours.base), &["r0", "r2", "ymm2", "ymm3"], "batches");
            }
        }
    }

    #[test]
    fn the_lamps_of_the_slices_are_the_same_without_a_mask() {
        const SLICES: usize = 1024;
        let (title, ours) = (image(), changed());
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as u32
        };
        let last = SLICES as u32 - 1;
        let mut cases: Vec<(u32, u32)> = (0..32).flat_map(|m| [(0, m), (3, 3 + m), (last - m, last)]).collect();
        cases.extend([(0, last), (1, last), (0, last - 1), (517, 900)]);
        for _ in 0..100 {
            let (a, b) = (random() % 1024, random() % 1024);
            cases.push((a.min(b), a.max(b)));
        }
        for (first, end) in cases {
            for lamp in [0, 1, 200, 511] {
                let fresh: Vec<u32> = (0..32 + 2 * SLICES)
                    .map(|n| match n {
                        _ if !(16..16 + 2 * SLICES).contains(&n) => GUARD,
                        n if n < 16 + SLICES => 0x3FF,
                        _ => 0,
                    })
                    .collect();
                let done = |base: usize| {
                    let mut words = fresh.clone();
                    let frame = words.as_mut_ptr() as usize + 64 + 0x80;
                    let after = lamps(base, frame, (first, end), lamp, 1);
                    let table = |at: u64| at.wrapping_sub(frame as u64) as i64;
                    assert_eq!((table(after.gpr[RDX]), table(after.gpr[RCX])), (i64::from(first) * 4 - 0x80, i64::from(first) * 4 + 0xF80));
                    let at = |n: usize| n != RBP && n != RCX && n != RDX;
                    (words, Registers { gpr: std::array::from_fn(|n| if at(n) { after.gpr[n] } else { 0 }), ..after })
                };
                let (a, b) = (done(title.base), done(ours.base));
                let mut wanted = fresh.clone();
                for n in first as usize..=end as usize {
                    wanted[16 + n] = (fresh[16 + n] as i32).min(lamp as i32) as u32;
                    wanted[16 + SLICES + n] = (fresh[16 + SLICES + n] as i32).max(lamp as i32) as u32;
                }
                assert!(a.0 == wanted, "title {first}..={end} lamp {lamp}");
                assert!(b.0 == wanted, "ours {first}..={end} lamp {lamp}");
                only_these_differ(&a.1, &b.1, &["r0", "r8", "r9", "ymm1", "ymm2", "ymm3"], "lamps");
            }
        }
    }

    #[test]
    fn ours_are_written_and_nothing_else() {
        let (title, ours) = (image(), changed());
        for one in [&BATCHES, &LAMPS] {
            let (at, all) = (one.title.at, one.title.bytes.len() + 1);
            let mut wanted = title.read(at, all);
            wanted[one.begins..][..one.ours.len()].copy_from_slice(one.ours);
            assert_eq!(ours.read(at, all), wanted, "{}", one.what);
            // SAFETY: synthetic image.
            assert!(unsafe { put(ours.base, one) }.unwrap_err().contains("not the code"));
        }
    }
}

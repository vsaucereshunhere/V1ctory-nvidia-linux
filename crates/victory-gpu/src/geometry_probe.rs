//! Bounded GPU snapshots of skinned data. The added barriers can mask a race.
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::Graphics::{Direct3D::ID3DBlob, Direct3D12::*};
use windows::core::s;

use crate::host::{HostList, compile, host, transition};

pub(crate) mod writes;
pub(crate) mod values;
pub(crate) mod writer;
pub(crate) mod backing;
pub(crate) mod order;
pub(crate) mod live;
pub(crate) mod suppress;

const ROW: u64 = 96;
fn row() -> u64 {
    ROW + if values::enabled() { values::WORDS as u64 * 4 } else { 0 }
}
const MAX: usize = 96;
static SENT: AtomicU64 = AtomicU64::new(0);
static SHOWN: AtomicU64 = AtomicU64::new(0);
const SOURCE: &str = r#"
cbuffer Params : register(b0) { uint InputOffset, Bank0Bytes, Bank1Bytes, Output; }
ByteAddressBuffer Job : register(t0);
#if PRODUCER
RWByteAddressBuffer Bank0 : register(u1);
RWByteAddressBuffer Bank1 : register(u2);
#else
ByteAddressBuffer Bank0 : register(t1);
ByteAddressBuffer Bank1 : register(t2);
#endif
RWByteAddressBuffer Back : register(u0);
groupshared uint4 Partial[64];

uint LoadBank(uint bank, uint at) {
    uint value = 0u;
    [branch]
    if (bank == 0u) value = Bank0.Load(at);
    else value = Bank1.Load(at);
    return value;
}

[numthreads(64,1,1)]
void main(uint lane : SV_GroupIndex) {
    uint word = Job.Load(InputOffset);
    uint bank = (word & 0x03000000u) != 0u ? 1u : 0u;
    uint offset = (word & 0x00ffffffu) << 4u;
    uint len = bank == 0u ? Bank0Bytes : Bank1Bytes;
    uint valid = 0u;
    if (offset < len && len - offset >= 48u) valid = 1u;
    uint count = 0u, magic = 0u;
    if (valid != 0u) {
        count = LoadBank(bank, offset);
        magic = LoadBank(bank, offset + 4u);
    }
    // Native PreSkinD starts positions 32 bytes into each job. Bit 29
    // selects float3, otherwise bit 28 distinguishes the packed strides.
    uint stride = (word & 0x20000000u) != 0u ? 12u : ((word & 0x10000000u) != 0u ? 4u : 8u);
    uint checkedCount = 0u;
    if (valid != 0u && magic == 0xdeadbeefu) {
        checkedCount = min(count, min(16384u, (len - offset - 32u) / stride));
    }
    uint4 acc = 0u;
    for (uint i = lane; i < checkedCount * (stride / 4u); i += 64u) {
        uint value = LoadBank(bank, offset + 32u + i * 4u);
#if EXACT_WORDS
        if (i < EXACT_WORDS) Back.Store(Output + 96u + i * 4u, value);
#endif
        uint mix = value ^ ((i + 1u) * 0x9e3779b9u);
        mix = (mix ^ (mix >> 16u)) * 0x85ebca6bu;
        mix ^= mix >> 13u;
        acc.x ^= mix;
        acc.y += mix;
        acc.z += ((value ^ (value >> 16u)) * (i + 1u));
        if (stride == 12u && (value & 0x7f800000u) == 0x7f800000u) acc.w++;
    }
    Partial[lane] = acc;
    GroupMemoryBarrierWithGroupSync();
    [unroll]
    for (uint step = 32u; step != 0u; step >>= 1u) {
        if (lane < step) {
            uint4 a = Partial[lane];
            uint4 b = Partial[lane + step];
            Partial[lane] = uint4(a.x ^ b.x, a.yzw + b.yzw);
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (lane == 0u) {
        Back.Store4(Output, uint4(word, bank, offset, valid));
        [unroll]
        for (uint j = 0u; j < 3u; ++j) {
            uint4 values = 0u;
            [branch]
            if (valid != 0u) {
                [branch]
                if (bank == 0u) values = Bank0.Load4(offset + j * 16u);
                else values = Bank1.Load4(offset + j * 16u);
            }
            Back.Store4(Output + 16u + j * 16u, values);
        }
        Back.Store4(Output + 64u, uint4(count, checkedCount, stride, magic));
        Back.Store4(Output + 80u, Partial[0]);
    }
}
"#;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    live::enabled() || *ON.get_or_init(|| std::env::var_os("VICTORY_GEOMETRY_GPU").is_some_and(|v| v == "1"))
}

pub(crate) fn wanted(producer: bool) -> bool {
    let frame = crate::frame::current();
    // Capture three adjacent frames and leave the intervening frames alone.
    if frame % 16 >= 3 {
        return false;
    }
    static COUNTS: Mutex<(u64, [usize; 2])> = Mutex::new((0, [0; 2]));
    let mut counts = COUNTS.lock().unwrap_or_else(|e| e.into_inner());
    if counts.0 != frame {
        *counts = (frame, [0; 2]);
    }
    let count = &mut counts.1[usize::from(producer)];
    if *count >= MAX {
        return false;
    }
    *count += 1;
    true
}

/// Range of tagged lists sent between consecutive observed presents.
pub(crate) fn present_span() -> (u64, u64) {
    let through = SENT.load(Ordering::Acquire);
    (SHOWN.swap(through, Ordering::AcqRel), through)
}

struct Pipeline {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

impl Pipeline {
    fn make(producer: bool) -> windows::core::Result<Self> {
        let device = &host().ok_or_else(windows::core::Error::empty)?.device;
        let exact = if values::enabled() { values::WORDS } else { 0 };
        let source = format!("#define PRODUCER {}\n#define EXACT_WORDS {exact}\n{SOURCE}", u8::from(producer));
        let code = compile(&source, s!("main"), s!("cs_5_1"))?;
        let view = |kind, register| D3D12_ROOT_PARAMETER {
            ParameterType: kind,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: register, RegisterSpace: 0 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let bank = if producer { D3D12_ROOT_PARAMETER_TYPE_UAV } else { D3D12_ROOT_PARAMETER_TYPE_SRV };
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 4 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            view(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            view(bank, 1),
            view(bank, 2),
            view(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            ..Default::default()
        };
        let mut blob: Option<ID3DBlob> = None;
        // SAFETY: descriptors, bytecode and output pointers live through
        // their calls; the serialized blob stays alive while making the root.
        unsafe {
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root = device.CreateRootSignature(0, bytes)?;
            let pso = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })?;
            Ok(Self { root, pso })
        }
    }
}

pub(crate) struct Sample {
    pub(crate) frame: u64,
    pub(crate) shader: &'static str,
    pub(crate) producer: bool,
    pub(crate) bases: [u64; 2],
    pub(crate) copies: [u64; 2],
    pub(crate) sizes: [u32; 2],
    /// A producer's private scratch fill, valid until its list is retired.
    pub(crate) exact_input: Option<usize>,
}

/// One output and readback allocation per sampled list. The results land
/// at the list's existing fence.
pub(crate) struct Batch {
    card: ID3D12Resource,
    back: ID3D12Resource,
    samples: Vec<Sample>,
}

impl Batch {
    pub(crate) fn new() -> Option<Self> {
        let host = host()?;
        let bytes = row() * MAX as u64;
        Some(Self { card: host.uav_buffer(bytes)?, back: host.read_back_buffer(bytes)?, samples: Vec::new() })
    }

    pub(crate) fn record(&mut self, list: &HostList, input: (u64, u32), banks: [(u64, u32); 2], sample: Sample) -> bool {
        let n = self.samples.len();
        if n >= MAX {
            return false;
        }
        static PIPES: [OnceLock<Option<Pipeline>>; 2] = [const { OnceLock::new() }; 2];
        let Some(p) = PIPES[usize::from(sample.producer)].get_or_init(|| {
            Pipeline::make(sample.producer)
                .map_err(|error| tracing::warn!(%error, producer = sample.producer, "geometry GPU probe creation failed")).ok()
        }) else {
            return false;
        };
        let l = &list.list;
        let words = [input.1, banks[0].1, banks[1].1, n as u32 * row() as u32];
        // SAFETY: an open direct list, validated live GPU views and private
        // writable output. The caller invalidates or restores pipeline state.
        unsafe {
            if n == 0 {
                l.ResourceBarrier(&[transition(&self.card, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            }
            l.ResourceBarrier(&[crate::indirect::uav_barrier()]);
            l.SetComputeRootSignature(&p.root);
            l.SetPipelineState(&p.pso);
            l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            l.SetComputeRootShaderResourceView(1, input.0);
            if sample.producer {
                l.SetComputeRootUnorderedAccessView(2, banks[0].0);
                l.SetComputeRootUnorderedAccessView(3, banks[1].0);
            } else {
                l.SetComputeRootShaderResourceView(2, banks[0].0);
                l.SetComputeRootShaderResourceView(3, banks[1].0);
            }
            l.SetComputeRootUnorderedAccessView(4, self.card.GetGPUVirtualAddress());
            l.Dispatch(1, 1, 1);
            l.ResourceBarrier(&[crate::indirect::uav_barrier()]);
        }
        self.samples.push(sample);
        true
    }

    pub(crate) fn finish(&self, list: &HostList) {
        if self.samples.is_empty() {
            return;
        }
        // SAFETY: private live buffers and an open list.
        unsafe {
            list.list.ResourceBarrier(&[transition(&self.card, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.list.CopyBufferRegion(&self.back, 0, &self.card, 0, row() * self.samples.len() as u64);
            list.list.ResourceBarrier(&[transition(&self.card, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        }
    }

    pub(crate) fn note_sent(&self, list: u64, submission: u64) {
        if !self.samples.is_empty() {
            for (index, sample) in self.samples.iter().enumerate() {
                let Some(input) = sample.exact_input else { continue };
                // SAFETY: submission prep filled the private scratch and
                // keeps it alive through this call and the GPU dispatch.
                let word = unsafe { (input as *const u32).read_unaligned() };
                let bank = usize::from(word & 0x0300_0000 != 0);
                let offset = ((word & 0x00ff_ffff) << 4) as usize + 32;
                let bytes = (sample.sizes[bank] as usize).saturating_sub(offset).min(values::WORDS * 4);
                let from = sample.bases[bank] as usize + offset;
                if live::active() {
                    // Second word of the probe's independent CBV snapshot.
                    let vertices = unsafe { ((input + 4) as *const u32).read_unaligned() };
                    let stride = if word & 0x2000_0000 != 0 { 12 } else if word & 0x1000_0000 != 0 { 4 } else { 8 };
                    let bytes = bytes.min((vertices as usize).saturating_mul(stride));
                    if offset <= sample.sizes[bank] as usize {
                        live::seed(sample.copies[bank], from - 32, bytes + 32, submission, list, index);
                    }
                    values::track(sample.copies[bank], from, bytes);
                } else {
                    values::track(sample.copies[bank], from, bytes);
                }
            }
            let tag = SENT.fetch_add(1, Ordering::AcqRel) + 1;
            tracing::info!(tag, list, submission, samples = self.samples.len(), "geometry GPU probe submitted");
        }
    }

    pub(crate) fn next_index(&self) -> usize {
        self.samples.len()
    }

    pub(crate) fn land(&self, list: u64) {
        if self.samples.is_empty() {
            return;
        }
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE { Begin: 0, End: row() as usize * self.samples.len() };
        // SAFETY: the list has run and the readback holds every recorded row.
        unsafe {
            if self.back.Map(0, Some(&range), Some(&mut data)).is_err() || data.is_null() {
                tracing::warn!(list, "geometry GPU probe readback failed");
                return;
            }
            for (i, sample) in self.samples.iter().enumerate() {
                let at = data.cast::<u8>().add(i * row() as usize);
                let words = std::slice::from_raw_parts(at.cast::<u32>(), ROW as usize / size_of::<u32>());
                let bank = (words[1] & 1) as usize;
                let address = sample.bases[bank] + u64::from(words[2]);
                let role = if sample.producer { "after-skinning" } else { "before-draw" };
                tracing::info!(
                    recorded = sample.frame, list, index = i, role, shader = sample.shader,
                    header = format_args!("{address:#x}"), copy = sample.copies[bank], word = format_args!("{:#x}", words[0]),
                    valid = words[3] == 1, data = format_args!("{:x?}", &words[4..16]),
                    vertices = words[16], checked = words[17], stride = words[18], marker = format_args!("{:#x}", words[19]),
                    digest = format_args!("{:x?}", &words[20..23]), nonfinite = words[23], "geometry GPU probe"
                );
                let exact_bytes = (words[17] as usize * words[18] as usize).min(values::WORDS * 4);
                if values::enabled() && exact_bytes > 0 {
                    let raw = std::slice::from_raw_parts(at.add(ROW as usize), exact_bytes);
                    tracing::info!(
                        recorded = sample.frame, list, index = i, role, shader = sample.shader, copy = sample.copies[bank],
                        from = address + 32, stride = words[18], checked = words[17], data = %values::Hex(raw),
                        "geometry value GPU"
                    );
                }
            }
            self.back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }
}

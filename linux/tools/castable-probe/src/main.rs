//! H7b test: can a 32-bit UAV texture be made castable to R9G9B9E5 and then
//! read back through an R9G9B9E5 view, under vkd3d-proton?
//!
//! usage: castable-probe.exe castable|plain
//!   castable: CreateCommittedResource3 with the castable list [R32_UINT, R9G9B9E5]
//!   plain:    the same texture without a castable list (the control)
//! A compute shader writes the packed word 0xC1010100 through the R32_UINT UAV.
//! A second shader reads texel (0,0) through the R9G9B9E5 SRV. Decoded, the
//! word is (256, 128, 64, 1): exponent 24, mantissas 256, 128, 64. Any other
//! value is a failure (or a device loss). Each mode runs in its own process.

use std::mem::ManuallyDrop;

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, PCSTR, s};

const R32_UINT: DXGI_FORMAT = DXGI_FORMAT(42);
const R9G9B9E5: DXGI_FORMAT = DXGI_FORMAT(67);
const EXPECT: [f32; 4] = [256.0, 128.0, 64.0, 1.0];

const SHADER: &str = "
RWTexture2D<uint> dst : register(u0);
Texture2D<float4> src : register(t0);
RWStructuredBuffer<float4> outv : register(u1);
[numthreads(1,1,1)] void WriteMain() { dst[int2(0,0)] = 0xC1010100u; }
[numthreads(1,1,1)] void ReadMain() { outv[0] = src.Load(int3(0,0,0)); }
";

fn check(name: &str, hr: windows::core::Result<()>) -> bool {
    match hr {
        Ok(()) => {
            println!("ok    {name}");
            true
        }
        Err(e) => {
            println!("FAIL  {name}: {e}");
            false
        }
    }
}

fn barrier(resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: ManuallyDrop::new(Some(resource.clone())),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn heap(kind: D3D12_HEAP_TYPE) -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES {
        Type: kind,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
        MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
    }
}

fn compile(entry: PCSTR, target: PCSTR) -> windows::core::Result<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    // SAFETY: the source is a static string; the outputs are out-parameters.
    unsafe {
        D3DCompile(
            SHADER.as_ptr().cast(),
            SHADER.len(),
            None,
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            None,
        )?;
    }
    code.ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-1)))
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "castable".into());
    let castable = mode == "castable";
    println!("mode: {mode}");
    // SAFETY: plain D3D12 calls on objects created here, all checked.
    unsafe {
        let mut device: Option<ID3D12Device> = None;
        if !check("D3D12CreateDevice (12_0)", D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)) {
            return;
        }
        let Some(device) = device else { return };
        let Ok(device10) = windows::core::Interface::cast::<ID3D12Device10>(&device) else {
            println!("FAIL  ID3D12Device10");
            return;
        };

        // The shared texture: 256x256 R32_UINT, UAV.
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: R32_UINT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
        };
        let castables = [R32_UINT, R9G9B9E5];
        let mut texture: Option<ID3D12Resource> = None;
        let made = device10.CreateCommittedResource3(
            &heap(D3D12_HEAP_TYPE_DEFAULT),
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_BARRIER_LAYOUT_COMMON,
            None,
            None::<&ID3D12ProtectedResourceSession>,
            if castable { Some(&castables) } else { None },
            &mut texture,
        );
        if !check("CreateCommittedResource3 (R32_UINT UAV)", made) {
            println!("device removed reason: {:?}", device.GetDeviceRemovedReason());
            return;
        }
        let Some(texture) = texture else { return };

        // Output buffer: one float4 for the read-back.
        let buffer_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: 16,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        let mut out_buf: Option<ID3D12Resource> = None;
        if !check(
            "CreateCommittedResource (output buffer)",
            device.CreateCommittedResource(&heap(D3D12_HEAP_TYPE_DEFAULT), D3D12_HEAP_FLAG_NONE, &buffer_desc, D3D12_RESOURCE_STATE_COMMON, None, &mut out_buf),
        ) {
            return;
        }
        let out_buf = out_buf.unwrap();
        let mut readback: Option<ID3D12Resource> = None;
        let mut rb_desc = buffer_desc;
        rb_desc.Flags = D3D12_RESOURCE_FLAG_NONE;
        if !check(
            "CreateCommittedResource (read-back)",
            device.CreateCommittedResource(&heap(D3D12_HEAP_TYPE_READBACK), D3D12_HEAP_FLAG_NONE, &rb_desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut readback),
        ) {
            return;
        }
        let readback = readback.unwrap();

        // Heap: 0 = SRV (R9G9B9E5 on the texture), 1 = UAV (R32_UINT), 2 = UAV (buffer).
        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 3,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        let Ok(views) = device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&heap_desc) else {
            println!("FAIL  CreateDescriptorHeap");
            return;
        };
        let inc = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let cpu = views.GetCPUDescriptorHandleForHeapStart();
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + i * inc };

        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: R9G9B9E5,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: 0, ResourceMinLODClamp: 0.0 },
            },
        };
        let uav_tex = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: R32_UINT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
        };
        let uav_buf = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: 1, StructureByteStride: 16, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_NONE },
            },
        };
        device.CreateShaderResourceView(&texture, Some(&srv), at(0));
        device.CreateUnorderedAccessView(&texture, None::<&ID3D12Resource>, Some(&uav_tex), at(1));
        device.CreateUnorderedAccessView(&out_buf, None::<&ID3D12Resource>, Some(&uav_buf), at(2));

        // Root signature: one descriptor table covering heap entries 0..3.
        let ranges = [
            D3D12_DESCRIPTOR_RANGE { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV, NumDescriptors: 1, BaseShaderRegister: 0, RegisterSpace: 0, OffsetInDescriptorsFromTableStart: 0 },
            D3D12_DESCRIPTOR_RANGE { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV, NumDescriptors: 1, BaseShaderRegister: 0, RegisterSpace: 0, OffsetInDescriptorsFromTableStart: 1 },
            D3D12_DESCRIPTOR_RANGE { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV, NumDescriptors: 1, BaseShaderRegister: 1, RegisterSpace: 0, OffsetInDescriptorsFromTableStart: 2 },
        ];
        let param = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: ranges.len() as u32, pDescriptorRanges: ranges.as_ptr() },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: 1,
            pParameters: &param,
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let mut blob: Option<ID3DBlob> = None;
        let mut err: Option<ID3DBlob> = None;
        if !check(
            "D3D12SerializeRootSignature",
            D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1_0, &mut blob, Some(&mut err)),
        ) {
            return;
        }
        let blob = blob.unwrap();
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize());
        let Ok(root): windows::core::Result<ID3D12RootSignature> = device.CreateRootSignature(0, bytes) else {
            println!("FAIL  CreateRootSignature");
            return;
        };

        let pso = |entry: PCSTR| -> windows::core::Result<ID3D12PipelineState> {
            let code = compile(entry, s!("cs_5_0"))?;
            let bc = D3D12_SHADER_BYTECODE {
                pShaderBytecode: code.GetBufferPointer(),
                BytecodeLength: code.GetBufferSize(),
            };
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                CS: bc,
                NodeMask: 0,
                CachedPSO: D3D12_CACHED_PIPELINE_STATE::default(),
                Flags: D3D12_PIPELINE_STATE_FLAG_NONE,
            };
            device.CreateComputePipelineState(&desc)
        };
        let Ok(write_pso) = pso(s!("WriteMain")) else {
            println!("FAIL  compile/create WriteMain (D3DCompile or PSO)");
            return;
        };
        let Ok(read_pso) = pso(s!("ReadMain")) else {
            println!("FAIL  compile/create ReadMain (D3DCompile or PSO)");
            return;
        };
        println!("ok    shaders compiled and PSOs made");

        let Ok(queue): windows::core::Result<ID3D12CommandQueue> = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            Priority: 0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        }) else {
            println!("FAIL  CreateCommandQueue");
            return;
        };
        let Ok(alloc): windows::core::Result<ID3D12CommandAllocator> = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) else {
            println!("FAIL  CreateCommandAllocator");
            return;
        };
        let Ok(list): windows::core::Result<ID3D12GraphicsCommandList> = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None) else {
            println!("FAIL  CreateCommandList");
            return;
        };
        let gpu = views.GetGPUDescriptorHandleForHeapStart();
        list.SetDescriptorHeaps(&[Some(views.clone())]);
        list.SetComputeRootSignature(&root);
        list.SetComputeRootDescriptorTable(0, gpu);

        // Write: COMMON -> UAV, dispatch, UAV -> SRV, read: dispatch, copy out.
        list.SetPipelineState(&write_pso);
        list.ResourceBarrier(&[barrier(&texture, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.Dispatch(1, 1, 1);
        list.ResourceBarrier(&[barrier(&texture, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
        list.SetPipelineState(&read_pso);
        list.ResourceBarrier(&[barrier(&out_buf, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.Dispatch(1, 1, 1);
        list.ResourceBarrier(&[barrier(&out_buf, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyBufferRegion(&readback, 0, &out_buf, 0, 16);
        if !check("record and close", list.Close()) {
            return;
        }
        let as_list: ID3D12CommandList = list.cast().unwrap();
        queue.ExecuteCommandLists(&[Some(as_list)]);

        let Ok(fence): windows::core::Result<ID3D12Fence> = device.CreateFence(0, D3D12_FENCE_FLAG_NONE) else {
            println!("FAIL  CreateFence");
            return;
        };
        let event = CreateEventW(None, false, false, None).unwrap();
        queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, event).unwrap();
        WaitForSingleObject(event, 10_000);

        println!("device removed reason: {:?}", device.GetDeviceRemovedReason());
        let mut mapped: *mut std::ffi::c_void = std::ptr::null_mut();
        if !check("map read-back", readback.Map(0, None, Some(&mut mapped))) {
            return;
        }
        let got = std::slice::from_raw_parts(mapped as *const f32, 4).to_vec();
        readback.Unmap(0, None);
        println!("read through the R9G9B9E5 view: {got:?}");
        println!("expected:                       {EXPECT:?}");
        println!("{}", if got == EXPECT { "RESULT: match" } else { "RESULT: MISMATCH" });
    }
}

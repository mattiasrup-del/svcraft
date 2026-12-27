//! WGSL -> SPIR-V at build time. Every shaders/<name>.wgsl gets common.wgsl put in front of it.
use naga::back::spv;
use naga::proc::{BoundsCheckPolicies, BoundsCheckPolicy};
use naga::valid::{Capabilities, ValidationFlags, Validator};
use std::{env, fs, path::Path};

fn main() {
    println!("cargo:rerun-if-changed=shaders");
    println!("cargo:rerun-if-changed=build.rs");
    let out = env::var("OUT_DIR").unwrap();
    let common = fs::read_to_string("shaders/common.wgsl").unwrap();
    for name in ["update", "cull", "hiz", "trans", "sort", "world", "sky", "overlay", "companion"] {
        let src = format!("{common}\n{}", fs::read_to_string(format!("shaders/{name}.wgsl")).unwrap());
        let module = naga::front::wgsl::parse_str(&src).unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(&src)));
        // The sort loops over a count read from a buffer (the same for the whole workgroup); naga cannot prove that, so its uniformity check is off.
        let flags = ValidationFlags::all() - ValidationFlags::CONTROL_FLOW_UNIFORMITY;
        let info = Validator::new(flags, Capabilities::IMMEDIATES)
            .validate(&module)
            .unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(&src)));
        let un = BoundsCheckPolicy::Unchecked;
        let opts = spv::Options {
            lang_version: (1, 5),
            flags: spv::WriterFlags::empty(),
            fake_missing_bindings: false,
            bounds_check_policies: BoundsCheckPolicies { index: un, buffer: un, image_load: un, binding_array: un },
            zero_initialize_workgroup_memory: spv::ZeroInitializeWorkgroupMemoryMode::None,
            force_loop_bounding: false,
            emit_int_div_checks: false,
            // every binding used in the shaders keeps its own group/binding number
            binding_map: module
                .global_variables
                .iter()
                .filter_map(|(_, g)| g.binding)
                .map(|b| (b, spv::BindingInfo { descriptor_set: b.group, binding: b.binding, binding_array_size: None, external_texture: false }))
                .collect(),
            ..Default::default()
        };
        let words = spv::write_vec(&module, &info, &opts, None).unwrap_or_else(|e| panic!("{name}: {e}"));
        let words = strip_strides(words);
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        fs::write(Path::new(&out).join(format!("{name}.spv")), bytes).unwrap();
    }
}

/// naga decorates every array with ArrayStride and every struct member with Offset, but Vulkan forbids that in workgroup and function memory
/// (VUID-StandaloneSpirv-None-10684). Those are never shared with a buffer in our shaders, so the decoration goes.
fn strip_strides(w: Vec<u32>) -> Vec<u32> {
    let ops = |w: &[u32]| { let mut v = vec![]; let mut i = 5; while i < w.len() { let n = (w[i] >> 16) as usize; v.push((w[i] & 0xffff, i, n)); i += n; } v };
    let all = ops(&w);
    let pointed = |classes: &[u32]| -> Vec<u32> { all.iter().filter(|o| o.0 == 32 && classes.contains(&w[o.1 + 2])).map(|o| w[o.1 + 3]).collect() };
    let local = pointed(&[4, 7]); // Workgroup, Function
    let buffers = pointed(&[2, 9, 12]); // Uniform, PushConstant, StorageBuffer
    let in_struct: Vec<u32> = all.iter().filter(|o| o.0 == 30).flat_map(|o| w[o.1 + 2..o.1 + o.2].to_vec()).collect();
    let mut out = w[..5].to_vec();
    for (op, i, n) in all {
        let layout = (op == 71 && w[i + 2] == 6) || (op == 72 && matches!(w[i + 3], 5 | 7 | 35)); // ArrayStride | ColMajor, MatrixStride, Offset
        if layout && local.contains(&w[i + 1]) {
            assert!(!buffers.contains(&w[i + 1]) && !in_struct.contains(&w[i + 1]), "a type is used both in a buffer and in local memory");
            continue;
        }
        out.extend_from_slice(&w[i..i + n]);
    }
    out
}

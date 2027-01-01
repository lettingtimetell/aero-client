//! Compiling a WGSL module for one device, entry point by entry point, without the code that
//! normally creates it.
//!
//! DirectX 12 compiles an entry point (with FXC) only when a pipeline that uses it is created,
//! and FXC rejects some code that Vulkan accepts: an internal compiler error then reaches wgpu's
//! error handler, which ends the process. Many pipelines are created only when something is
//! switched on (a video export, a shader pack, a mod), so starting the game does not reach them.
//! [`compile_entry_points`] gives every entry point a pipeline of its own, built from what the
//! shader declares: wgpu derives the bind group layouts, the vertex inputs get one vertex buffer,
//! a fragment stage gets a stand-in vertex stage that feeds exactly its inputs and a colour
//! target per output. This module's tests run it over every shader the renderer and `mc-ui`
//! create (`every_shader_compiles_on_directx_12`), with a guard that fails when a file gains a
//! shader the list does not know. A test module: nothing here is in the game.

use std::fmt::Write as _;

use wgpu::naga;

/// A device of `backends` alone (`wgpu::Backends::DX12` for FXC), with the features and limits
/// the client's own device asks for (ray tracing included, where the adapter has it); `None`
/// when this PC has no such adapter.
///
/// The instance has no debugging flags, as in a shipped build, whatever this build is: with
/// `wgpu::InstanceFlags::DEBUG` (a debug build's default) DirectX 12 compiles with FXC's
/// optimizer off, and the internal compiler errors players meet come from that optimizer.
#[must_use]
pub fn device_for(backends: wgpu::Backends) -> Option<(wgpu::Device, wgpu::AdapterInfo)> {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = backends;
    descriptor.flags = wgpu::InstanceFlags::empty();
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .ok()?;
    let info = adapter.get_info();
    let (device, _queue) = crate::Gpu::request_device(&adapter, true).ok()?;
    Some((device, info))
}

/// Run `create` inside error scopes and say what they caught: a rejected shader or pipeline is
/// reported instead of reaching the device's error handler.
fn caught<T>(device: &wgpu::Device, create: impl FnOnce() -> T) -> Result<T, String> {
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let out_of_memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let made = create();
    // Popped innermost first, every one; the futures are ready at once on native wgpu.
    let errors = [
        pollster::block_on(validation.pop()),
        pollster::block_on(out_of_memory.pop()),
        pollster::block_on(internal.pop()),
    ];
    match errors.into_iter().flatten().next() {
        Some(error) => Err(error.to_string().replace('\n', " ")),
        None => Ok(made),
    }
}

/// What went wrong creating `name`'s module or the pipeline of one of its entry points, one line
/// each (empty: everything was created). See the module docs for how each pipeline is built.
#[must_use]
pub fn compile_entry_points(device: &wgpu::Device, name: &str, wgsl: &str) -> Vec<String> {
    let module = match naga::front::wgsl::parse_str(wgsl) {
        Ok(module) => module,
        Err(error) => {
            return vec![format!(
                "{name}: does not parse: {}",
                error.emit_to_string(wgsl)
            )]
        }
    };
    let shader = match caught(device, || {
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(name),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        })
    }) {
        Ok(shader) => shader,
        Err(error) => return vec![format!("{name}: module: {error}")],
    };
    let mut problems = Vec::new();
    for entry in &module.entry_points {
        let result = match entry.stage {
            naga::ShaderStage::Vertex => vertex_pipeline(device, &module, entry, &shader),
            naga::ShaderStage::Fragment => fragment_pipeline(device, &module, entry, &shader),
            naga::ShaderStage::Compute => caught(device, || {
                device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some(&entry.name),
                    layout: None,
                    module: &shader,
                    entry_point: Some(&entry.name),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    cache: None,
                })
            })
            .map(drop),
            _ => Ok(()),
        };
        if let Err(error) = result {
            problems.push(format!("{name} `{}`: {error}", entry.name));
        }
    }
    problems
}

/// One `@location` of an entry point's inputs or outputs: where, what type, how interpolated.
struct Varying {
    location: u32,
    scalar: naga::Scalar,
    components: u32,
    interpolation: Option<naga::Interpolation>,
    sampling: Option<naga::Sampling>,
}

/// The `@location` bindings of `ty` bound as `binding` (a struct's members, or the value itself),
/// and whether `@builtin(frag_depth)` is among them.
fn varyings(
    module: &naga::Module,
    binding: Option<&naga::Binding>,
    ty: naga::Handle<naga::Type>,
    out: &mut Vec<Varying>,
    frag_depth: &mut bool,
) {
    match binding {
        Some(naga::Binding::Location {
            location,
            interpolation,
            sampling,
            ..
        }) => {
            let (scalar, components) = match module.types[ty].inner {
                naga::TypeInner::Scalar(scalar) => (scalar, 1),
                naga::TypeInner::Vector { size, scalar } => (scalar, size as u32),
                _ => return,
            };
            out.push(Varying {
                location: *location,
                scalar,
                components,
                interpolation: *interpolation,
                sampling: *sampling,
            });
        }
        Some(naga::Binding::BuiltIn(naga::BuiltIn::FragDepth)) => *frag_depth = true,
        Some(naga::Binding::BuiltIn(_)) => {}
        None => {
            if let naga::TypeInner::Struct { members, .. } = &module.types[ty].inner {
                for member in members {
                    varyings(module, member.binding.as_ref(), member.ty, out, frag_depth);
                }
            }
        }
    }
}

/// A depth target for pipelines that need one: a vertex stage alone has no colour target, and a
/// fragment stage that writes `frag_depth` needs a depth buffer.
fn depth_target() -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format: wgpu::TextureFormat::Depth32Float,
        depth_write_enabled: Some(true),
        depth_compare: Some(wgpu::CompareFunction::Always),
        stencil: wgpu::StencilState::default(),
        bias: wgpu::DepthBiasState::default(),
    }
}

/// A vertex entry point with one vertex buffer holding all of its `@location` inputs and no
/// fragment stage.
fn vertex_pipeline(
    device: &wgpu::Device,
    module: &naga::Module,
    entry: &naga::EntryPoint,
    shader: &wgpu::ShaderModule,
) -> Result<(), String> {
    let mut inputs = Vec::new();
    let mut unused = false;
    for argument in &entry.function.arguments {
        varyings(
            module,
            argument.binding.as_ref(),
            argument.ty,
            &mut inputs,
            &mut unused,
        );
    }
    let mut attributes = Vec::new();
    let mut offset = 0;
    for input in &inputs {
        let format = vertex_format(input.scalar, input.components)
            .ok_or_else(|| format!("no vertex format for input @location({})", input.location))?;
        attributes.push(wgpu::VertexAttribute {
            format,
            offset,
            shader_location: input.location,
        });
        offset += format.size();
    }
    let buffers = [Some(wgpu::VertexBufferLayout {
        array_stride: offset.max(4),
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &attributes,
    })];
    caught(device, || {
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(&entry.name),
            layout: None,
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some(&entry.name),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: if attributes.is_empty() { &[] } else { &buffers },
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(depth_target()),
            multisample: wgpu::MultisampleState::default(),
            fragment: None,
            multiview_mask: None,
            cache: None,
        })
    })
    .map(drop)
}

/// A fragment entry point behind a stand-in vertex stage that writes exactly its inputs (same
/// locations, types and interpolation), with a colour target per output.
fn fragment_pipeline(
    device: &wgpu::Device,
    module: &naga::Module,
    entry: &naga::EntryPoint,
    shader: &wgpu::ShaderModule,
) -> Result<(), String> {
    let mut inputs = Vec::new();
    let mut unused = false;
    for argument in &entry.function.arguments {
        varyings(
            module,
            argument.binding.as_ref(),
            argument.ty,
            &mut inputs,
            &mut unused,
        );
    }
    let mut outputs = Vec::new();
    let mut frag_depth = false;
    if let Some(result) = &entry.function.result {
        varyings(
            module,
            result.binding.as_ref(),
            result.ty,
            &mut outputs,
            &mut frag_depth,
        );
    }
    let stand_in = stand_in_vertex_wgsl(&inputs)?;
    let vertex = caught(device, || {
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("stand-in vertex stage"),
            source: wgpu::ShaderSource::Wgsl(stand_in.as_str().into()),
        })
    })
    .map_err(|error| format!("stand-in vertex stage: {error}"))?;
    let mut targets: Vec<Option<wgpu::ColorTargetState>> = Vec::new();
    for output in &outputs {
        let format = color_format(output.scalar, output.components)
            .ok_or_else(|| format!("no colour format for output @location({})", output.location))?;
        let slot = output.location as usize;
        if targets.len() <= slot {
            targets.resize(slot + 1, None);
        }
        targets[slot] = Some(wgpu::ColorTargetState {
            format,
            blend: None,
            write_mask: wgpu::ColorWrites::ALL,
        });
    }
    let depth_stencil = (frag_depth || targets.is_empty()).then(depth_target);
    caught(device, || {
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(&entry.name),
            layout: None,
            vertex: wgpu::VertexState {
                module: &vertex,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some(&entry.name),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &targets,
            }),
            multiview_mask: None,
            cache: None,
        })
    })
    .map(drop)
}

/// A vertex stage whose outputs are `inputs` (zeros) and a position.
fn stand_in_vertex_wgsl(inputs: &[Varying]) -> Result<String, String> {
    let mut wgsl =
        String::from("struct StandInOut {\n    @builtin(position) position: vec4<f32>,\n");
    for input in inputs {
        let scalar = match input.scalar.kind {
            naga::ScalarKind::Float if input.scalar.width == 4 => "f32",
            naga::ScalarKind::Sint if input.scalar.width == 4 => "i32",
            naga::ScalarKind::Uint if input.scalar.width == 4 => "u32",
            _ => {
                return Err(format!(
                    "input @location({}) has no stand-in type",
                    input.location
                ))
            }
        };
        let ty = match input.components {
            1 => scalar.to_owned(),
            n => format!("vec{n}<{scalar}>"),
        };
        let interpolation = match input.interpolation {
            Some(naga::Interpolation::Perspective) => Some("perspective"),
            Some(naga::Interpolation::Linear) => Some("linear"),
            Some(naga::Interpolation::Flat) => Some("flat"),
            Some(naga::Interpolation::PerVertex) | None => None,
        };
        let sampling = match input.sampling {
            Some(naga::Sampling::Center) => Some("center"),
            Some(naga::Sampling::Centroid) => Some("centroid"),
            Some(naga::Sampling::Sample) => Some("sample"),
            Some(naga::Sampling::First) => Some("first"),
            Some(naga::Sampling::Either) => Some("either"),
            None => None,
        };
        let attribute = match (interpolation, sampling) {
            (Some(interpolation), Some(sampling)) => {
                format!(" @interpolate({interpolation}, {sampling})")
            }
            (Some(interpolation), None) => format!(" @interpolate({interpolation})"),
            _ => String::new(),
        };
        let _ = writeln!(
            wgsl,
            "    @location({}){attribute} v{}: {ty},",
            input.location, input.location
        );
    }
    wgsl.push_str(
        "};\n@vertex\nfn vs() -> StandInOut {\n    var out: StandInOut;\n    \
         out.position = vec4<f32>(0.0, 0.0, 0.0, 1.0);\n    return out;\n}\n",
    );
    Ok(wgsl)
}

/// The vertex format that feeds a `components`-wide input of `scalar`.
fn vertex_format(scalar: naga::Scalar, components: u32) -> Option<wgpu::VertexFormat> {
    use wgpu::VertexFormat as F;
    if scalar.width != 4 {
        return None;
    }
    Some(match (scalar.kind, components) {
        (naga::ScalarKind::Float, 1) => F::Float32,
        (naga::ScalarKind::Float, 2) => F::Float32x2,
        (naga::ScalarKind::Float, 3) => F::Float32x3,
        (naga::ScalarKind::Float, 4) => F::Float32x4,
        (naga::ScalarKind::Uint, 1) => F::Uint32,
        (naga::ScalarKind::Uint, 2) => F::Uint32x2,
        (naga::ScalarKind::Uint, 3) => F::Uint32x3,
        (naga::ScalarKind::Uint, 4) => F::Uint32x4,
        (naga::ScalarKind::Sint, 1) => F::Sint32,
        (naga::ScalarKind::Sint, 2) => F::Sint32x2,
        (naga::ScalarKind::Sint, 3) => F::Sint32x3,
        (naga::ScalarKind::Sint, 4) => F::Sint32x4,
        _ => return None,
    })
}

/// A colour format a `components`-wide output of `scalar` can be written to: no more
/// components than the output has (wgpu's rule), so a three-wide output gets a two-wide format.
fn color_format(scalar: naga::Scalar, components: u32) -> Option<wgpu::TextureFormat> {
    use wgpu::TextureFormat as F;
    Some(match (scalar.kind, components) {
        (naga::ScalarKind::Float, 1) => F::R16Float,
        (naga::ScalarKind::Float, 2 | 3) => F::Rg16Float,
        (naga::ScalarKind::Float, 4) => F::Rgba16Float,
        (naga::ScalarKind::Uint, 1) => F::R32Uint,
        (naga::ScalarKind::Uint, 2 | 3) => F::Rg32Uint,
        (naga::ScalarKind::Uint, 4) => F::Rgba32Uint,
        (naga::ScalarKind::Sint, 1) => F::R32Sint,
        (naga::ScalarKind::Sint, 2 | 3) => F::Rg32Sint,
        (naga::ScalarKind::Sint, 4) => F::Rgba32Sint,
        _ => return None,
    })
}

/// The text of `const <name>: &str = r#"...`"#;` in a Rust source file: how the check reads the
/// shaders written inline in other modules without making their constants public.
///
/// # Panics
/// When `source` has no such constant (it was renamed or is no longer a raw string): the list
/// must follow.
#[must_use]
pub fn inline_wgsl<'a>(source: &'a str, name: &str) -> &'a str {
    let start = format!("const {name}: &str = r#\"");
    let begin = source
        .find(&start)
        .unwrap_or_else(|| panic!("no `{start}` in the file"))
        + start.len();
    let length = source[begin..]
        .find("\"#;")
        .unwrap_or_else(|| panic!("`{name}` has no end"));
    &source[begin..begin + length]
}

/// How many times each Rust file under `dir` creates a shader module from WGSL (counts
/// `ShaderSource::Wgsl(` and [`PipelineMaker::shader`](crate::shared_parts::PipelineMaker::shader)
/// calls), by path relative to `dir` with `/` separators. Files without any are left out, and so
/// are this checker's own file and `shared_parts.rs`, which makes what the others hand it.
///
/// # Panics
/// When `dir` cannot be read.
#[must_use]
pub fn wgsl_sites(dir: &std::path::Path) -> std::collections::BTreeMap<String, usize> {
    fn walk(
        root: &std::path::Path,
        dir: &std::path::Path,
        out: &mut std::collections::BTreeMap<String, usize>,
    ) {
        let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        for entry in entries {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs")
                && path
                    .file_name()
                    .is_some_and(|name| name != "shader_check.rs" && name != "shared_parts.rs")
            {
                let text = std::fs::read_to_string(&path).expect("readable source");
                let count = text.matches("ShaderSource::Wgsl(").count()
                    + text.matches("maker.shader(").count();
                if count > 0 {
                    let relative = path.strip_prefix(root).expect("under the root");
                    let key = relative.to_string_lossy().replace('\\', "/");
                    out.insert(key, count);
                }
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One shader the client creates, as the code that creates it builds the source.
    struct Source {
        /// The file whose code creates it: relative to `src/`, or to `mc-ui`'s `src/` after
        /// `mc-ui:`.
        file: &'static str,
        /// A name for the report.
        name: &'static str,
        wgsl: String,
    }

    /// Every file that creates shader modules from WGSL, with how many times [`wgsl_sites`] finds
    /// it doing so (tests included). A file that gains one fails `the_list_knows_every_shader`
    /// until the new shader is added to [`corpus`] and its count here is updated.
    const SITES: [(&str, usize); 57] = [
        ("entity/hitbox.rs", 1),
        ("entity/nameplate.rs", 3),
        ("entity/render.rs", 3),
        // Both shaders of the file go through one closure.
        ("entity/render/limbs.rs", 1),
        ("entity/render/pack_shadow.rs", 1),
        ("entity/tile.rs", 1),
        ("entity/tilepass.rs", 2),
        ("export/capture.rs", 1),
        ("export/preview.rs", 1),
        ("loading_scene/curtain.rs", 1),
        ("loading_scene/expo.rs", 1),
        ("loading_scene/glass.rs", 1),
        ("loading_scene/lounge.rs", 1),
        ("loading_scene/rain.rs", 1),
        ("loading_scene/shore.rs", 1),
        ("loading_scene/sky_train/gpu.rs", 1),
        ("menu_scene/render.rs", 1),
        ("particle/phase.rs", 1),
        ("pipeline.rs", 3),
        ("pipeline/hand_shape.rs", 1),
        ("pipeline/panorama_blur.rs", 2),
        ("pipeline/world_scale.rs", 1),
        ("post/ao.rs", 1),
        ("post/ascii.rs", 1),
        ("post/blur.rs", 1),
        ("post/motion_grade.rs", 1),
        ("post/overlay.rs", 6),
        ("post/pipeline.rs", 4),
        ("post/taa.rs", 1),
        ("post/velocity.rs", 1),
        ("post/velocity_blur.rs", 1),
        ("post/view_geometry.rs", 1),
        ("ray_probe.rs", 1),
        ("shaderpack/dreamy.rs", 3),
        ("shaderpack/godrays.rs", 1),
        ("shaderpack/grade.rs", 1),
        ("shaderpack/ground_fog.rs", 1),
        // Its own tests run the shader's functions; the ray traced pack's module holds them too.
        ("shaderpack/materials.rs", 1),
        ("shaderpack/post.rs", 1),
        ("shaderpack/rays.rs", 1),
        // The second counts pixels in its own tests.
        ("shaderpack/raytrace.rs", 2),
        ("shaderpack/shadow.rs", 1),
        ("shaderpack/sky.rs", 1),
        // The third is the test scene of its own tests.
        ("shaderpack/underwater.rs", 3),
        ("shaderpack/weather.rs", 1),
        ("sky/clouds.rs", 1),
        ("sky/custom.rs", 1),
        ("sky/dome.rs", 1),
        ("sky/fog.rs", 1),
        ("sky/volumetric.rs", 2),
        ("sky/weather.rs", 2),
        ("terrain/aniso.rs", 1),
        ("terrain/overlay.rs", 1),
        ("terrain/pack.rs", 1),
        // The second is the atlas probe of its own tests.
        ("terrain/phase.rs", 2),
        ("terrain/styled_outline.rs", 1),
        ("world_directions.rs", 1),
    ];

    /// [`SITES`] for `mc-ui`, whose GUI shaders run on the same device (relative to its `src/`).
    const UI_SITES: [(&str, usize); 3] = [
        // The first makes two: the glass and its smaller copies.
        ("screens/modmenu/glass.rs", 2),
        ("widget/fractional/draw.rs", 1),
        ("widget/gpu.rs", 1),
    ];

    /// The multisampled spelling of a shader that binds the scene's depth buffer (see
    /// `Gpu::depth_texture`), as `sky::fog` and `sky::volumetric` make it.
    fn multisampled_depth(wgsl: &str) -> String {
        wgsl.replace("texture_depth_2d", "texture_depth_multisampled_2d")
    }

    /// Every shader module the renderer and `mc-ui` create outside their tests, built as the
    /// creating code builds it, both depth-buffer spellings where there are two (`msaaSamples` 1
    /// and 4). `mc-ui`'s are read from its sources (it depends on this crate, not the reverse).
    #[allow(clippy::too_many_lines)] // One list.
    fn corpus() -> Vec<Source> {
        let hitbox = include_str!("entity/hitbox.rs");
        let nameplate = include_str!("entity/nameplate.rs");
        let entity = include_str!("entity/render.rs");
        let item_shape = include_str!("entity/item_shape.rs");
        let pack_shadow = include_str!("entity/render/pack_shadow.rs");
        let tile = include_str!("entity/tile.rs");
        let tilepass = include_str!("entity/tilepass.rs");
        let particle = include_str!("particle/phase.rs");
        let pipeline = include_str!("pipeline.rs");
        let hand_shape = include_str!("pipeline/hand_shape.rs");
        let panorama = include_str!("pipeline/panorama_blur.rs");
        let overlay = include_str!("post/overlay.rs");
        let post_chain = include_str!("post/pipeline.rs");
        let rays = include_str!("shaderpack/rays.rs");
        let shadow = include_str!("shaderpack/shadow.rs");
        let directions = include_str!("world_directions.rs");
        let volumetric = include_str!("sky/volumetric.wgsl");
        let ui_glass = include_str!("../../mc-ui/src/screens/modmenu/glass.rs");
        let ui_lens = include_str!("../../mc-ui/src/screens/modmenu/lens.rs");
        let ui_widgets = include_str!("../../mc-ui/src/widget/gpu.rs");
        let fog = include_str!("sky/fog.wgsl");
        let mut list = vec![
            (
                "entity/hitbox.rs",
                "hitboxes",
                inline_wgsl(hitbox, "HITBOX_WGSL").to_owned(),
            ),
            (
                "entity/nameplate.rs",
                "nameplate",
                inline_wgsl(nameplate, "NAMEPLATE_WGSL").to_owned(),
            ),
            (
                "entity/nameplate.rs",
                "nameplate glyph",
                inline_wgsl(nameplate, "NAMEPLATE_GLYPH_WGSL").to_owned(),
            ),
            (
                "entity/render.rs",
                "entity",
                inline_wgsl(entity, "ENTITY_WGSL").to_owned(),
            ),
            (
                "entity/render.rs",
                "debug geometry",
                inline_wgsl(entity, "DEBUG_GEOMETRY_WGSL").to_owned(),
            ),
            (
                "entity/render.rs",
                "spectator outline composite",
                inline_wgsl(entity, "OUTLINE_COMPOSITE_WGSL").to_owned(),
            ),
            (
                "entity/render/limbs.rs",
                "players and armour as boxes",
                [
                    inline_wgsl(entity, "ENTITY_WGSL"),
                    crate::entity::limb::LIMB_WGSL,
                ]
                .concat(),
            ),
            (
                "entity/render/limbs.rs",
                "players and armour as boxes, shared sheets",
                crate::entity::limb::sheet_wgsl(inline_wgsl(entity, "ENTITY_WGSL")),
            ),
            (
                "entity/render/pack_shadow.rs",
                "entity pack shadow",
                format!(
                    "{}\n{}",
                    crate::shaderpack::COMMON_WGSL,
                    inline_wgsl(pack_shadow, "SHADOW_WGSL")
                ),
            ),
            (
                "entity/tile.rs",
                "beacon",
                inline_wgsl(tile, "BEACON_WGSL").to_owned(),
            ),
            (
                "entity/tilepass.rs",
                "tile entities",
                inline_wgsl(tilepass, "TILE_WGSL").to_owned(),
            ),
            (
                "entity/tilepass.rs",
                "end portal",
                inline_wgsl(tilepass, "END_PORTAL_WGSL").to_owned(),
            ),
            (
                "export/capture.rs",
                "export nv12",
                include_str!("export/nv12.wgsl").to_owned(),
            ),
            (
                "export/preview.rs",
                "export preview",
                include_str!("export/preview.wgsl").to_owned(),
            ),
            (
                "loading_scene/curtain.rs",
                "loading curtain",
                include_str!("loading_scene/curtain.wgsl").to_owned(),
            ),
            (
                "loading_scene/expo.rs",
                "expo hall",
                include_str!("loading_scene/expo.wgsl").to_owned(),
            ),
            (
                "loading_scene/glass.rs",
                "loading glass",
                include_str!("loading_scene/glass.wgsl").to_owned(),
            ),
            (
                "loading_scene/lounge.rs",
                "loading lounge",
                include_str!("loading_scene/lounge.wgsl").to_owned(),
            ),
            (
                "loading_scene/lounge.rs",
                "loading lounge, lighter",
                crate::loading_scene::lounge::shader_text(
                    include_str!("loading_scene/lounge.wgsl"),
                    true,
                )
                .into_owned(),
            ),
            (
                "loading_scene/rain.rs",
                "loading rain garden",
                include_str!("loading_scene/rain.wgsl").to_owned(),
            ),
            (
                "loading_scene/shore.rs",
                "loading shore",
                include_str!("loading_scene/shore.wgsl").to_owned(),
            ),
            (
                "loading_scene/sky_train/gpu.rs",
                "sky train",
                include_str!("loading_scene/sky_train.wgsl").to_owned(),
            ),
            (
                "menu_scene/render.rs",
                "title screen scene",
                include_str!("menu_scene/menu_scene.wgsl").to_owned(),
            ),
            (
                "particle/phase.rs",
                "particles",
                inline_wgsl(particle, "PARTICLE_WGSL").to_owned(),
            ),
            (
                "pipeline.rs",
                "first-person hand/item",
                inline_wgsl(pipeline, "FIRST_PERSON_WGSL").to_owned(),
            ),
            (
                "pipeline.rs",
                "first-person map",
                inline_wgsl(pipeline, "FIRST_PERSON_MAP_WGSL").to_owned(),
            ),
            (
                "pipeline/hand_shape.rs",
                "first-person item from its kept shape",
                [
                    inline_wgsl(pipeline, "FIRST_PERSON_WGSL"),
                    inline_wgsl(item_shape, "SHAPE_WGSL"),
                    inline_wgsl(hand_shape, "HAND_SHAPE_WGSL"),
                ]
                .concat(),
            ),
            (
                "pipeline.rs",
                "scene blit",
                inline_wgsl(pipeline, "SCENE_BLIT_WGSL").to_owned(),
            ),
            (
                "pipeline/panorama_blur.rs",
                "panorama blur",
                inline_wgsl(panorama, "FS_SHADER").to_owned(),
            ),
            (
                "pipeline/panorama_blur.rs",
                "panorama composite",
                inline_wgsl(panorama, "COMPOSITE_SHADER").to_owned(),
            ),
            (
                "pipeline/world_scale.rs",
                "world stretch",
                include_str!("pipeline/world_scale.wgsl").to_owned(),
            ),
            (
                "post/ao.rs",
                "ambient occlusion",
                crate::post::ao::shader_source(1),
            ),
            (
                "post/ao.rs",
                "ambient occlusion (MSAA)",
                crate::post::ao::shader_source(4),
            ),
            (
                "post/ascii.rs",
                "ascii",
                include_str!("post/ascii.wgsl").to_owned(),
            ),
            (
                "post/blur.rs",
                "menu blur",
                include_str!("post/blur.wgsl").to_owned(),
            ),
            (
                "post/motion_grade.rs",
                "motion blur and colour grade",
                include_str!("post/motion_grade.wgsl").to_owned(),
            ),
            (
                "post/overlay.rs",
                "overlay",
                include_str!("post/overlay.wgsl").to_owned(),
            ),
            (
                "post/overlay.rs",
                "portal",
                include_str!("post/portal.wgsl").to_owned(),
            ),
            (
                "post/overlay.rs",
                "opaque overlay",
                include_str!("post/opaque.wgsl").to_owned(),
            ),
            (
                "post/overlay.rs",
                "vignette",
                include_str!("post/vignette.wgsl").to_owned(),
            ),
            (
                "post/overlay.rs",
                "underwater overlay",
                include_str!("post/underwater.wgsl").to_owned(),
            ),
            (
                "post/overlay.rs",
                "fire overlay",
                inline_wgsl(overlay, "FIRE_WGSL").to_owned(),
            ),
            (
                "post/pipeline.rs",
                "post chain",
                include_str!("post/post.wgsl").to_owned(),
            ),
            (
                "post/pipeline.rs",
                "post chain bottom-left vertex",
                inline_wgsl(post_chain, "BOTTOM_LEFT_VERTEX_WGSL").to_owned(),
            ),
            (
                "post/pipeline.rs",
                "post chain flip",
                inline_wgsl(post_chain, "FLIP_SHADER_WGSL").to_owned(),
            ),
            (
                "post/pipeline.rs",
                "post chain special vertex",
                inline_wgsl(post_chain, "SPECIAL_VERTEX_WGSL").to_owned(),
            ),
            (
                "post/taa.rs",
                "fxaa",
                include_str!("post/fxaa.wgsl").to_owned(),
            ),
            (
                "post/taa.rs",
                "taa",
                include_str!("post/taa.wgsl").to_owned(),
            ),
            (
                "post/taa.rs",
                "taa sharpen",
                include_str!("post/taa_sharpen.wgsl").to_owned(),
            ),
            (
                "post/velocity.rs",
                "velocity",
                include_str!("post/velocity.wgsl").to_owned(),
            ),
            (
                "post/velocity_blur.rs",
                "velocity blur",
                include_str!("post/velocity_blur.wgsl").to_owned(),
            ),
            (
                "post/view_geometry.rs",
                "view geometry",
                crate::post::view_geometry::prepass_source(1),
            ),
            (
                "post/view_geometry.rs",
                "view geometry (MSAA)",
                crate::post::view_geometry::prepass_source(4),
            ),
            (
                "shaderpack/dreamy.rs",
                "dreamy atmosphere",
                crate::shaderpack::dreamy::atmosphere_source(),
            ),
            (
                "shaderpack/dreamy.rs",
                "dreamy glow",
                crate::shaderpack::dreamy::glow_source(),
            ),
            (
                "shaderpack/dreamy.rs",
                "dreamy finish",
                crate::shaderpack::dreamy::finish_source(),
            ),
            (
                "shaderpack/godrays.rs",
                "light rays",
                crate::shaderpack::godrays::LightRays::WGSL.to_owned(),
            ),
            (
                "shaderpack/grade.rs",
                "grade bake",
                crate::shaderpack::grade::GradeLut::BAKE_WGSL.to_owned(),
            ),
            (
                "shaderpack/ground_fog.rs",
                "ground fog",
                crate::shaderpack::ground_fog::GroundFog::WGSL.to_owned(),
            ),
            (
                "shaderpack/materials.rs",
                "material maps",
                include_str!("shaderpack/materials.wgsl").to_owned(),
            ),
            (
                "shaderpack/post.rs",
                "shader pack final",
                format!(
                    "{}\n{}",
                    crate::shaderpack::COMMON_WGSL,
                    include_str!("shaderpack/final.wgsl")
                ),
            ),
            (
                "shaderpack/rays.rs",
                "rays composite",
                inline_wgsl(rays, "COMPOSITE_WGSL").to_owned(),
            ),
            (
                "ray_probe.rs",
                "ray tracing start check",
                crate::ray_probe::WGSL.to_owned(),
            ),
            (
                "shaderpack/raytrace.rs",
                "ray traced packs",
                crate::shaderpack::raytrace::shader_source(),
            ),
            (
                "shaderpack/shadow.rs",
                "shadow map entity restore",
                inline_wgsl(shadow, "RESTORE_WGSL").to_owned(),
            ),
            (
                "shaderpack/sky.rs",
                "shader pack sky",
                crate::shaderpack::sky::shader_source(),
            ),
            (
                "shaderpack/underwater.rs",
                "underwater world",
                crate::shaderpack::underwater::world_source(),
            ),
            (
                "shaderpack/underwater.rs",
                "underwater snow",
                crate::shaderpack::underwater::snow_source(),
            ),
            (
                "shaderpack/weather.rs",
                "shader pack weather",
                crate::shaderpack::weather::weather_source(),
            ),
            (
                "sky/clouds.rs",
                "clouds",
                include_str!("sky/clouds.wgsl").to_owned(),
            ),
            (
                "sky/custom.rs",
                "custom sky",
                include_str!("sky/custom_sky.wgsl").to_owned(),
            ),
            (
                "sky/dome.rs",
                "sky dome",
                include_str!("sky/dome.wgsl").to_owned(),
            ),
            ("sky/fog.rs", "fog", fog.to_owned()),
            ("sky/fog.rs", "fog (MSAA)", multisampled_depth(fog)),
            (
                "sky/volumetric.rs",
                "volumetric noise",
                include_str!("sky/volumetric_noise.wgsl").to_owned(),
            ),
            (
                "sky/volumetric.rs",
                "volumetric clouds",
                volumetric.to_owned(),
            ),
            (
                "sky/volumetric.rs",
                "volumetric clouds (MSAA)",
                multisampled_depth(volumetric),
            ),
            (
                "sky/weather.rs",
                "weather",
                include_str!("sky/weather.wgsl").to_owned(),
            ),
            (
                "sky/weather.rs",
                "lightning",
                include_str!("sky/lightning.wgsl").to_owned(),
            ),
            (
                "terrain/aniso.rs",
                "terrain (anisotropic)",
                crate::terrain::phase::aniso::shader_source(),
            ),
            (
                "terrain/overlay.rs",
                "block overlay",
                include_str!("terrain/overlay.wgsl").to_owned(),
            ),
            (
                "terrain/pack.rs",
                "terrain (shader pack)",
                crate::terrain::phase::pack::shader_source(),
            ),
            (
                "terrain/phase.rs",
                "terrain",
                include_str!("terrain/terrain.wgsl").to_owned(),
            ),
            (
                "terrain/styled_outline.rs",
                "styled outline",
                include_str!("terrain/styled_outline.wgsl").to_owned(),
            ),
            (
                "world_directions.rs",
                "world directions",
                inline_wgsl(directions, "WORLD_DIRECTIONS_WGSL").to_owned(),
            ),
            (
                "mc-ui:screens/modmenu/glass.rs",
                "mod menu glass",
                inline_wgsl(ui_glass, "GLASS_WGSL").to_owned(),
            ),
            (
                "mc-ui:screens/modmenu/glass.rs",
                "mod menu glass mips",
                inline_wgsl(ui_glass, "MIP_WGSL").to_owned(),
            ),
            (
                "mc-ui:screens/modmenu/glass.rs",
                "mod menu lens",
                inline_wgsl(ui_lens, "LENS_WGSL").to_owned(),
            ),
            (
                "mc-ui:widget/fractional/draw.rs",
                "fractional GUI",
                include_str!("../../mc-ui/src/widget/fractional/shader.wgsl").to_owned(),
            ),
            (
                "mc-ui:widget/gpu.rs",
                "GUI",
                inline_wgsl(ui_widgets, "SHADER").to_owned(),
            ),
        ];
        list.drain(..)
            .map(|(file, name, wgsl)| Source { file, name, wgsl })
            .collect()
    }

    /// Every file that creates shader modules is in [`SITES`] or [`UI_SITES`] with its current
    /// count, and every such file has at least one shader in [`corpus`].
    #[test]
    fn the_list_knows_every_shader() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let corpus = corpus();
        for (src, sites, prefix) in [
            (manifest.join("src"), &SITES[..], ""),
            (manifest.join("../mc-ui/src"), &UI_SITES[..], "mc-ui:"),
        ] {
            let found = wgsl_sites(&src);
            let listed: std::collections::BTreeMap<String, usize> = sites
                .iter()
                .map(|(file, count)| ((*file).to_owned(), *count))
                .collect();
            assert_eq!(
                found, listed,
                "a file creates more or fewer shader modules than `SITES`/`UI_SITES` say: add \
                 the new shader to `corpus()` (or remove the old one) and update its count"
            );
            for (file, _) in sites {
                let file = format!("{prefix}{file}");
                assert!(
                    corpus.iter().any(|source| source.file == file),
                    "{file} creates shader modules, but none of them is in `corpus()`"
                );
            }
        }
    }

    /// Each of the client's shaders, compiled for DirectX 12 entry point by entry point (FXC,
    /// as on a player's PC), and for Vulkan as the control: a problem on both is the check's,
    /// a problem on DirectX 12 alone is a shader FXC rejects. Skipped where there is no adapter.
    #[test]
    fn every_shader_compiles_on_directx_12() {
        let corpus = corpus();
        let mut report = String::new();
        let mut checked = 0;
        for backends in [wgpu::Backends::DX12, wgpu::Backends::VULKAN] {
            let Some((device, info)) = device_for(backends) else {
                eprintln!("no {backends:?} adapter; skipped");
                continue;
            };
            checked += 1;
            let mut entry_points = 0;
            for source in &corpus {
                // The Ray Traced pack's shader needs ray queries, which only some devices have (the
                // game never creates it on the others).
                if source.wgsl.starts_with("enable wgpu_ray_query;")
                    && !device
                        .features()
                        .contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY)
                {
                    continue;
                }
                if let Ok(module) = naga::front::wgsl::parse_str(&source.wgsl) {
                    entry_points += module.entry_points.len();
                }
                for problem in compile_entry_points(&device, source.name, &source.wgsl) {
                    let _ = writeln!(report, "{:?} ({}): {problem}", info.backend, source.file);
                }
            }
            eprintln!(
                "{:?} on {}: {} shaders, {entry_points} entry points",
                info.backend,
                info.name,
                corpus.len()
            );
        }
        if checked == 0 {
            return;
        }
        assert!(report.is_empty(), "shaders that did not compile:\n{report}");
    }

    /// The functions of `module` that read the fourth part of a fragment's `@builtin(position)`,
    /// given to them directly or in the struct of the stage's inputs.
    fn readers_of_position_w(module: &naga::Module) -> Vec<String> {
        let is_position = |binding: Option<&naga::Binding>| {
            matches!(
                binding,
                Some(naga::Binding::BuiltIn(naga::BuiltIn::Position { .. }))
            )
        };
        let fragments = module
            .entry_points
            .iter()
            .filter(|entry| entry.stage == naga::ShaderStage::Fragment)
            .map(|entry| (entry.name.clone(), &entry.function));
        let helpers = module
            .functions
            .iter()
            .map(|(_, function)| (function.name.clone().unwrap_or_default(), function));
        let mut readers = Vec::new();
        for (name, function) in fragments.chain(helpers) {
            let whole_position = |handle| match function.expressions[handle] {
                naga::Expression::FunctionArgument(argument) => {
                    is_position(function.arguments[argument as usize].binding.as_ref())
                }
                naga::Expression::AccessIndex { base, index } => {
                    let naga::Expression::FunctionArgument(argument) = function.expressions[base]
                    else {
                        return false;
                    };
                    let ty = function.arguments[argument as usize].ty;
                    let naga::TypeInner::Struct { members, .. } = &module.types[ty].inner else {
                        return false;
                    };
                    members
                        .get(index as usize)
                        .is_some_and(|member| is_position(member.binding.as_ref()))
                }
                _ => false,
            };
            let reads_w = function
                .expressions
                .iter()
                .any(|(_, expression)| match expression {
                    naga::Expression::AccessIndex { base, index: 3 } => whole_position(*base),
                    naga::Expression::Swizzle {
                        size,
                        vector,
                        pattern,
                    } => {
                        pattern[..*size as usize].contains(&naga::SwizzleComponent::W)
                            && whole_position(*vector)
                    }
                    _ => false,
                });
            if reads_w {
                readers.push(name);
            }
        }
        readers
    }

    /// The fourth part of a fragment's position is w on DirectX 12 and 1 / w on Vulkan, so a
    /// shader that reads it draws two different pictures. The depth (`position.z`) or a varying
    /// of its own gives the distance on both.
    #[test]
    fn no_fragment_reads_the_w_of_its_position() {
        let wrong = "struct In { @location(0) uv: vec2<f32>, @builtin(position) at: vec4<f32> };
            fn far(in: In) -> f32 { return in.at.w; }
            @fragment fn through_a_helper(in: In) -> @location(0) vec4<f32> {
                return vec4<f32>(far(in));
            }
            @fragment fn itself(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
                return at.xyzw;
            }
            @fragment fn right(in: In) -> @location(0) vec4<f32> {
                return vec4<f32>(in.at.xyz, 1.0);
            }";
        let module = naga::front::wgsl::parse_str(wrong).expect("the example parses");
        assert_eq!(readers_of_position_w(&module), ["itself", "far"]);

        let mut report = String::new();
        for source in corpus() {
            let Ok(module) = naga::front::wgsl::parse_str(&source.wgsl) else {
                continue; // `every_shader_compiles_on_directx_12` reports it.
            };
            for name in readers_of_position_w(&module) {
                let _ = writeln!(report, "{} ({}): `{name}`", source.name, source.file);
            }
        }
        assert!(report.is_empty(), "these read position.w:\n{report}");
    }

    /// The stand-in vertex stage repeats a fragment stage's interpolation exactly, and the
    /// formats follow wgpu's component rule.
    #[test]
    fn the_stand_in_stage_matches_the_fragment_inputs() {
        let f32x3 = naga::Scalar::F32;
        let inputs = [
            Varying {
                location: 0,
                scalar: f32x3,
                components: 3,
                interpolation: Some(naga::Interpolation::Perspective),
                sampling: Some(naga::Sampling::Center),
            },
            Varying {
                location: 2,
                scalar: naga::Scalar::U32,
                components: 1,
                interpolation: Some(naga::Interpolation::Flat),
                sampling: None,
            },
        ];
        let wgsl = stand_in_vertex_wgsl(&inputs).unwrap();
        assert!(wgsl.contains("@location(0) @interpolate(perspective, center) v0: vec3<f32>,"));
        assert!(wgsl.contains("@location(2) @interpolate(flat) v2: u32,"));
        naga::front::wgsl::parse_str(&wgsl).expect("the stand-in stage parses");
        assert_eq!(color_format(f32x3, 3), Some(wgpu::TextureFormat::Rg16Float));
        assert_eq!(
            vertex_format(naga::Scalar::U32, 2),
            Some(wgpu::VertexFormat::Uint32x2)
        );
        assert_eq!(
            inline_wgsl(
                "const A_WGSL: &str = r#\"\n@vertex fn v() {}\n\"#;",
                "A_WGSL"
            ),
            "\n@vertex fn v() {}\n"
        );
    }
}

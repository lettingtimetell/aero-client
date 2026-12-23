// What a resource pack's normal and specular maps say (the LabPBR format), for `raytrace.wgsl`.
// Nothing here is bound to anything, so a test can run it on every device.

// Reflectance codes from here on are metals; the format names the first eight (`metal_f0`).
const FIRST_METAL: u32 = 230u;
// The code all over a texture without a specular map (`mc_assets::pbr::NO_MAP`).
const NO_SPECULAR: u32 = 254u;

// The normal in a normal map's red and green, along the texture's own axes: x toward its right, y
// toward its top, z out of the surface. Red runs from the left to the right, green from the top to
// the bottom: 0 faces the texture's top.
fn map_normal(rg: vec2<f32>) -> vec3<f32> {
    let xy = vec2<f32>(rg.x * 2.0 - 1.0, 1.0 - rg.y * 2.0);
    return vec3<f32>(xy, sqrt(max(1.0 - dot(xy, xy), 0.0)));
}

// How much of each color a metal reflects head-on. The texture's color (`albedo`, linear) tints a
// named metal, and is what any other reflects.
fn metal_f0(code: u32, albedo: vec3<f32>) -> vec3<f32> {
    // From the refractive index and the absorption the format lists.
    var named = array<vec3<f32>, 8>(
        vec3<f32>(0.531, 0.512, 0.496), // iron
        vec3<f32>(0.944, 0.776, 0.373), // gold
        vec3<f32>(0.912, 0.914, 0.920), // aluminum
        vec3<f32>(0.556, 0.555, 0.555), // chrome
        vec3<f32>(0.926, 0.721, 0.504), // copper
        vec3<f32>(0.632, 0.626, 0.641), // lead
        vec3<f32>(0.679, 0.642, 0.588), // platinum
        vec3<f32>(0.962, 0.949, 0.922), // silver
    );
    let which = code - FIRST_METAL;
    if (which < 8u) {
        return named[which] * albedo;
    }
    return albedo;
}

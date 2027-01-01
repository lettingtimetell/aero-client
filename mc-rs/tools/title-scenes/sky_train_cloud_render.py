"""Lights the cloud shapes of sky_train_cloud_shapes.py with Cycles (volume path tracing).

    blender --background --factory-startup --python sky_train_cloud_render.py -- DIR WIDTH SAMPLES [name ...]

For every DIR/<name>.npy it writes DIR/<name>-lit.npy: float32 [height, width, 4], bottom row first,
premultiplied: light of a sun at the right front, of a sun behind the cloud at the right, of the
sky, and the coverage.
"""
import math
import sys
import time

import bpy
import numpy as np

try:
    import openvdb as vdb
except ImportError:
    import pyopenvdb as vdb

args = sys.argv[sys.argv.index("--") + 1:]
folder, width, samples, names = args[0], int(args[1]), int(args[2]), args[3:]

# Where the light comes from: right, up, towards the viewer.
SUN_SIDE = (0.74, 0.60, 0.30)
SUN_BACK = (0.52, 0.52, -0.68)
ELEVATION = {"tower": 1.0, "bank": 3.0, "deck": 13.0, "puff": 8.0}
DENSITY = 95.0

bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene
scene.render.engine = "CYCLES"
prefs = bpy.context.preferences.addons["cycles"].preferences
device = "CPU"
for kind in ("OPTIX", "CUDA"):
    try:
        prefs.compute_device_type = kind
        prefs.get_devices()
        if any(d.type == kind for d in prefs.devices):
            for d in prefs.devices:
                d.use = d.type == kind
            device = "GPU"
            break
    except TypeError:
        pass
scene.cycles.device = device
print("device", device, prefs.compute_device_type)
scene.cycles.samples = samples
scene.cycles.use_adaptive_sampling = False
scene.cycles.use_denoising = True
scene.cycles.denoiser = "OPENIMAGEDENOISE"
scene.cycles.max_bounces = 96
scene.cycles.volume_bounces = 96
scene.cycles.transparent_max_bounces = 96
scene.cycles.volume_step_rate = 1.0
scene.cycles.volume_max_steps = 1024
scene.cycles.sample_clamp_indirect = 0
scene.render.film_transparent = True
scene.render.image_settings.file_format = "OPEN_EXR"
scene.render.image_settings.color_mode = "RGBA"
scene.render.image_settings.color_depth = "32"
scene.view_settings.view_transform = "Raw"

world = bpy.data.worlds.new("w")
scene.world = world
world.use_nodes = True
nodes, links = world.node_tree.nodes, world.node_tree.links
nodes.clear()
out = nodes.new("ShaderNodeOutputWorld")
bg = nodes.new("ShaderNodeBackground")
ramp = nodes.new("ShaderNodeValToRGB")
sep = nodes.new("ShaderNodeSeparateXYZ")
maprange = nodes.new("ShaderNodeMapRange")
coord = nodes.new("ShaderNodeTexCoord")
links.new(coord.outputs["Generated"], sep.inputs[0])
links.new(sep.outputs["Z"], maprange.inputs["Value"])
maprange.inputs["From Min"].default_value = -1
maprange.inputs["From Max"].default_value = 1
links.new(maprange.outputs["Result"], ramp.inputs["Fac"])
# The sky above is brighter than what the water and the city send up.
ramp.color_ramp.elements[0].position = 0.42
ramp.color_ramp.elements[0].color = (0.42, 0.42, 0.42, 1)
ramp.color_ramp.elements[1].position = 0.62
ramp.color_ramp.elements[1].color = (1, 1, 1, 1)
links.new(ramp.outputs["Color"], bg.inputs["Color"])
links.new(bg.outputs[0], out.inputs[0])

mat = bpy.data.materials.new("cloud")
mat.use_nodes = True
mn, ml = mat.node_tree.nodes, mat.node_tree.links
mn.clear()
mout = mn.new("ShaderNodeOutputMaterial")
scatter = mn.new("ShaderNodeVolumeScatter")
info = mn.new("ShaderNodeAttribute")
info.attribute_name = "density"
mul = mn.new("ShaderNodeMath")
mul.operation = "MULTIPLY"
mul.inputs[1].default_value = DENSITY
ml.new(info.outputs["Fac"], mul.inputs[0])
ml.new(mul.outputs[0], scatter.inputs["Density"])
scatter.inputs["Color"].default_value = (1, 1, 1, 1)
scatter.inputs["Anisotropy"].default_value = 0.55
ml.new(scatter.outputs[0], mout.inputs["Volume"])

sun_data = bpy.data.lights.new("sun", "SUN")
sun_data.angle = math.radians(1.5)
sun = bpy.data.objects.new("sun", sun_data)
scene.collection.objects.link(sun)
cam_data = bpy.data.cameras.new("cam")
cam_data.type = "ORTHO"
cam = bpy.data.objects.new("cam", cam_data)
scene.collection.objects.link(cam)
scene.camera = cam

import mathutils


def aim_sun(direction):
    right, up, front = direction
    v = mathutils.Vector((right, -front, up)).normalized()
    sun.rotation_euler = v.to_track_quat("Z", "Y").to_euler()


def render(path):
    scene.render.filepath = path
    bpy.ops.render.render(write_still=True)
    image = bpy.data.images.load(path)
    w, h = image.size
    px = np.empty(w * h * 4, dtype=np.float32)
    image.pixels.foreach_get(px)
    bpy.data.images.remove(image)
    return px.reshape(h, w, 4)


for name in names:
    start = time.time()
    w, h, d, res, kind = open(f"{folder}/{name}.txt").read().split()
    w, h, d, res = float(w), float(h), float(d), float(res)
    rho = np.load(f"{folder}/{name}.npy")  # x, y up, z to the viewer
    grid_array = np.ascontiguousarray(np.transpose(rho, (0, 2, 1))[:, ::-1, :])
    grid = vdb.FloatGrid()
    grid.copyFromArray(grid_array, tolerance=0.002)
    grid.name = "density"
    grid.gridClass = vdb.GridClass.FOG_VOLUME
    grid.transform = vdb.createLinearTransform(voxelSize=1.0 / res)
    grid.transform.postTranslate((-w / 2, -d / 2, 0.0))
    path = f"{folder}/{name}.vdb"
    vdb.write(path, grids=[grid])
    bpy.ops.object.volume_import(filepath=path, files=[{"name": f"{name}.vdb"}], directory=folder + "/")
    obj = bpy.context.object
    obj.rotation_euler = (0, 0, 0)
    obj.location = (0, 0, 0)
    obj.data.materials.append(mat)
    pitch = math.radians(ELEVATION[kind])
    # The picture holds the box seen from this elevation, with a little room.
    view_h = h * math.cos(pitch) + d * math.sin(pitch)
    centre = mathutils.Vector((0, 0, h / 2))
    back = mathutils.Vector((0, -math.cos(pitch), math.sin(pitch)))
    cam.location = centre + back * 6
    cam.rotation_euler = back.to_track_quat("Z", "Y").to_euler()
    scale = width / 2.6  # pixels per cloud unit
    scene.render.resolution_x = int(round(w * scale / 4) * 4)
    scene.render.resolution_y = int(round(view_h * 1.02 * scale / 4) * 4)
    scene.render.resolution_percentage = 100
    cam_data.ortho_scale = max(scene.render.resolution_x, scene.render.resolution_y) / scale
    layers = []
    sun.hide_render = False
    bg.inputs["Strength"].default_value = 0.0
    sun_data.energy = math.pi
    for direction in (SUN_SIDE, SUN_BACK):
        aim_sun(direction)
        layers.append(render(f"{folder}/{name}-tmp.exr"))
    sun.hide_render = True
    bg.inputs["Strength"].default_value = 1.0
    layers.append(render(f"{folder}/{name}-tmp.exr"))
    lit = np.stack([layers[0][..., 0], layers[1][..., 0], layers[2][..., 0], layers[2][..., 3]], axis=-1)
    np.save(f"{folder}/{name}-lit.npy", lit)
    bpy.data.objects.remove(obj)
    print(f"CLOUD {name} {lit.shape} max {lit.reshape(-1, 4).max(0)} {time.time() - start:.1f}s", flush=True)

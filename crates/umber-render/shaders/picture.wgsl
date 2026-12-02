// Draws the window from the kept picture of the document, and makes the smaller
// copies of that picture. `composite.wgsl` is what draws the picture itself.
//
// Four reads of one texture through the chip's own filter is the whole of what a
// pixel costs here, however many layers there are.

struct Window {
    // doc = screen * scale + offset + screen.yx * skew, exactly as in
    // `composite.wgsl`.
    scale: vec2<f32>,
    offset: vec2<f32>,
    doc_size: vec2<f32>,
    skew: vec2<f32>,
    // The surround, in display space.
    backdrop: vec4<f32>,
    // A step of one tap across the screen, in the document, and which of the
    // copies to read it from. Both zero at zoom 1 and above.
    step: vec2<f32>,
    level: f32,
    checker: f32,
};

@group(0) @binding(0) var<uniform> w: Window;
@group(0) @binding(1) var picture: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    return vec4<f32>(pos[vi], 0.0, 1.0);
}

// As in `composite.wgsl`.
fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let lower = c * 12.92;
    let higher = 1.055 * pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(higher, lower, c <= vec3<f32>(0.0031308));
}

@fragment
fn fs(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let screen = frag.xy;
    let doc = screen * w.scale + w.offset + screen.yx * w.skew;
    let uv = doc / w.doc_size;
    if (uv.x < 0.0 || uv.y < 0.0 || uv.x > 1.0 || uv.y > 1.0) {
        return vec4<f32>(w.backdrop.rgb, 1.0);
    }

    var acc: vec4<f32>;
    if (w.step.x == 0.0 && w.step.y == 0.0) {
        acc = textureSampleLevel(picture, samp, uv, 0.0);
    } else {
        // Two taps each way, over the square of document this pixel covers. Down
        // to half size that is what `tile_box` does to a layer. Further out the
        // smaller copies keep it at four, and the level is a fraction, so nothing
        // jumps from one copy to the next as the camera pulls back.
        let a = (w.step + vec2<f32>(-w.step.y, w.step.x)) * 0.5 / w.doc_size;
        let b = (w.step - vec2<f32>(-w.step.y, w.step.x)) * 0.5 / w.doc_size;
        acc = (textureSampleLevel(picture, samp, uv + a, w.level)
            + textureSampleLevel(picture, samp, uv - a, w.level)
            + textureSampleLevel(picture, samp, uv + b, w.level)
            + textureSampleLevel(picture, samp, uv - b, w.level)) * 0.25;
    }

    // Transparency, seen through. The two greys are 0.88 and 0.78 in display
    // space, decoded here once and for all rather than at every pixel.
    let odd = (floor(screen.x / w.checker) + floor(screen.y / w.checker)) % 2.0;
    let grey = mix(0.7484141, 0.5704816, odd);
    return vec4<f32>(linear_to_srgb(acc.rgb + grey * (1.0 - acc.a)), 1.0);
}

// One copy from the one twice its size. The tap sits where four pixels meet.
@fragment
fn fs_smaller(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let size = max(textureDimensions(picture) / 2u, vec2<u32>(1u));
    return textureSampleLevel(picture, samp, frag.xy / vec2<f32>(size), 0.0);
}

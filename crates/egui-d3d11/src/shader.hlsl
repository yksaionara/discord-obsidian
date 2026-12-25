// egui's shaders for Direct3D 11: the picture OpenGL draws with
// crates/vendor/egui_glow/src/shader/vertex.glsl and fragment.glsl, which say
// more about each step. A change to one belongs in the other.
//
// RustCord ships them compiled (vertex.cso, pixel.cso). After a change:
//     set RUSTCORD_WRITE_SHADERS=1
//     cargo test -p egui-d3d11
// A test fails while they weren't made from this file (shader.sum tells).

// Changes with every frame.
cbuffer Frame : register(b0) {
    // The window's size in points.
    float2 screen_size;
    float pixels_per_point;
    // The window's height in pixels.
    float height;
    // The v where the font texture's glyph rows start.
    float glyph_rows;
};

// Changes from mesh to mesh.
cbuffer Mesh : register(b1) {
    // How to draw glyphs. 0: this isn't the font texture; 1: grayscale
    // antialiasing; 2: LCD subpixel antialiasing, red on the left; 3: blue
    // on the left. -1: it isn't, and it is a frame of a video in NV12.
    float font;
    // What a video's brightnesses and colours stand for (see epaint's
    // `VideoColors`).
    float black;
    float light;
    float4 from_chroma;
};

Texture2D picture : register(t0);
// The blueness and redness of a frame of a video; `picture` has the
// brightness.
Texture2D chroma : register(t1);
SamplerState filtering : register(s0);

struct Corner {
    float2 pos : POSITION;
    float2 tc : TEXCOORD;
    float4 color : COLOR; // sRGB
    // The GpuShape this is a corner of (see epaint's mesh.rs): half the
    // quad's size in points, then its radius and code.
    float2 extent : EXTENT;
    uint2 shape : SHAPE;
};

struct Pixel {
    float4 pos : SV_Position;
    float4 color : COLOR;
    float2 tc : TEXCOORD;
    // The pixel's place relative to the shape's centre (points).
    float2 shape_pos : PLACE;
    // The shape's half size, corner radius and parameter (points).
    nointerpolation float4 shape : SHAPE;
    nointerpolation uint kind : KIND;
    // Whether this quad is a glyph, if the mesh has the font texture. Worked
    // out per corner, not per pixel: a pixel just outside the topmost glyphs
    // is above `glyph_rows`, and would leave the pixels next to it without a
    // derivative.
    nointerpolation uint glyph : GLYPH;
};

Pixel vertex(Corner corner) {
    Pixel pixel;
    pixel.pos = float4(
        2.0 * corner.pos.x / screen_size.x - 1.0,
        1.0 - 2.0 * corner.pos.y / screen_size.y,
        0.0,
        1.0);
    pixel.color = corner.color;
    pixel.tc = corner.tc;

    // The quad reaches past the shape by a margin worked out the same way as
    // `GpuShape::margin`.
    uint code = corner.shape.y;
    uint kind = code & 3;
    float right = (code >> 2) & 1;
    float down = (code >> 3) & 1;
    float param = (code >> 4) / 16.0;
    float one_pixel = 1.0 / pixels_per_point;
    float margin = kind == 3 ? 3.0 * param : (kind == 2 ? param + one_pixel : one_pixel);
    pixel.shape_pos = float2(right * 2.0 - 1.0, down * 2.0 - 1.0) * corner.extent;
    pixel.shape = float4(corner.extent - margin, corner.shape.x / 16.0, param);
    pixel.kind = kind;
    pixel.glyph = abs(corner.tc.y) >= glyph_rows;
    return pixel;
}

// -----------------------------------------------
// GpuShapes

// Signed distance (points) from a rounded rectangle's edge, negative inside.
float rounded_box_distance(float2 p, float2 half_size, float radius) {
    float2 q = abs(p) - half_size + radius;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
}

// The error function, to within 5e-4 (Abramowitz and Stegun 7.1.27).
float2 erf2(float2 x) {
    float2 s = sign(x);
    float2 a = abs(x);
    float2 t = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    t *= t;
    return s - s / (t * t);
}

float gaussian(float x, float sigma) {
    return exp(-(x * x) / (2.0 * sigma * sigma)) / (2.5066283 * sigma);
}

float shadow_row(float x, float y, float sigma, float radius, float2 half_size) {
    float delta = min(half_size.y - radius - abs(y), 0.0);
    float curved = half_size.x - radius + sqrt(max(0.0, radius * radius - delta * delta));
    float2 integral = 0.5 + 0.5 * erf2((x + float2(-curved, curved)) * (0.70710678 / sigma));
    return integral.y - integral.x;
}

// A rounded rectangle blurred by a Gaussian (CSS's box-shadow).
float rounded_box_shadow(float2 p, float2 half_size, float radius, float sigma) {
    float start = clamp(-3.0 * sigma, p.y - half_size.y, p.y + half_size.y);
    float end = clamp(3.0 * sigma, p.y - half_size.y, p.y + half_size.y);
    float dy = (end - start) / 4.0;
    float y = start + dy * 0.5;
    float value = 0.0;
    [unroll]
    for (int i = 0; i < 4; i++) {
        value += shadow_row(p.x, p.y - y, sigma, radius, half_size) * gaussian(y, sigma) * dy;
        y += dy;
    }
    return value;
}

// How much of this pixel the GpuShape covers.
float shape_coverage(Pixel pixel) {
    float2 half_size = pixel.shape.xy;
    float radius = pixel.shape.z;
    float param = pixel.shape.w;
    float covered;
    [branch]
    if (pixel.kind == 3) {
        covered = rounded_box_shadow(pixel.shape_pos, half_size, radius, param);
    } else {
        float d = rounded_box_distance(pixel.shape_pos, half_size, radius) * pixels_per_point;
        float inside = clamp(0.5 - d, 0.0, 1.0);
        // The outline goes from the edge out to `param` points outside it.
        float outside = clamp(0.5 - d + param * pixels_per_point, 0.0, 1.0);
        covered = pixel.kind == 2 ? outside - inside : inside;
    }
    return covered;
}

// -----------------------------------------------

// Interleaved gradient noise (Jimenez 2014), so flat gradients show no bands.
float3 dither(float3 color, float2 pos) {
    // OpenGL counts rows from the bottom.
    float2 n = float2(pos.x, height - pos.y);
    float noise = frac(52.9829189 * frac(0.06711056 * n.x + 0.00583715 * n.y));
    // A little less than a step, so flat colours aren't dithered.
    noise = (noise - 0.5) * 0.95;
    return color + noise / 255.0;
}

// 0-1 sRGB from 0-1 linear.
float3 srgb_from_linear(float3 color) {
    float3 low = color * 12.92;
    float3 high = 1.055 * pow(abs(color), 1.0 / 2.4) - 0.055;
    return color < 0.0031308 ? low : high;
}

float brightness(float2 tc) {
    return picture.SampleLevel(filtering, tc, 0.0).r;
}

// A frame of a video, of which this pixel covers `covers`.
float3 video(float2 tc, float2 covers) {
    // It has no mipmaps. Where a pixel covers more than one of its own, four
    // samples spread over them keep fine lines from flickering.
    float2 size;
    picture.GetDimensions(size.x, size.y);
    float2 d = 0.25 * max(covers - 1.0 / size, 0.0);
    float bright = 0.25 * (brightness(tc - d) + brightness(tc + d) + brightness(tc + float2(d.x, -d.y)) + brightness(tc + float2(-d.x, d.y)));
    float2 c = chroma.SampleLevel(filtering, tc, 0.0).rg - 128.0 / 255.0;
    return saturate((bright - black) * light + float3(from_chroma.x * c.y, -dot(from_chroma.yz, c), from_chroma.w * c.x));
}

// The font texture holds coverage ^ 0.45 for glyphs; this is the coverage
// itself. (It has no mipmaps.)
float glyph_coverage(float2 tc) {
    return pow(abs(picture.SampleLevel(filtering, tc, 0.0).a), 1.0 / 0.45);
}

struct Output {
    float4 color : SV_Target0;
    // How much of the background each colour channel loses (dual-source
    // blending), which LCD text needs.
    float4 blend : SV_Target1;
};

Output pixel(Pixel pixel) {
    // A negative v marks a glyph that is never drawn with LCD antialiasing; a
    // u moved up by 2 a glyph that is a mask for a fill (a gradient name).
    bool mask = pixel.tc.x >= 2.0;
    float2 tc = float2(mask ? pixel.tc.x - 2.0 : pixel.tc.x, abs(pixel.tc.y));

    // (The font texture holds nothing but opacities.)
    float4 texel = picture.Sample(filtering, tc);
    texel = font > 0.5 ? texel.a : float4(srgb_from_linear(texel.rgb), texel.a);
    float2 covers = fwidth(tc);
    [branch]
    if (font < 0.0) {
        texel = float4(video(tc, covers), 1.0);
    }
    float4 color = pixel.color * texel;
    [branch]
    if (pixel.kind != 0) {
        color *= shape_coverage(pixel);
    }
    float3 blend = color.a;

    // Glyph images have three texels per pixel, one per LCD subpixel. `d` is
    // one subpixel to the right on screen.
    float2 d = ddx(tc) / 3.0;
    [branch]
    if (font > 0.5 && pixel.glyph != 0) {
        float s1 = glyph_coverage(tc - 2.0 * d);
        float s2 = glyph_coverage(tc - d);
        float s3 = glyph_coverage(tc);
        float s4 = glyph_coverage(tc + d);
        float s5 = glyph_coverage(tc + 2.0 * d);
        float3 coverage;
        if (font > 1.5 && pixel.tc.y >= 0.0) {
            // Each channel takes its own subpixel, with an eighth of each
            // neighbour, as strong as ClearType's fringes.
            float left = 0.125 * (s1 + s3) + 0.75 * s2;
            float mid = 0.125 * (s2 + s4) + 0.75 * s3;
            float right = 0.125 * (s3 + s5) + 0.75 * s4;
            coverage = font > 2.5 ? float3(right, mid, left) : float3(left, mid, right);
        } else {
            coverage = (s2 + s3 + s4) / 3.0;
        }
        // The weight Chrome gives Discord's text; a mask has its plain
        // coverage.
        coverage = mask ? coverage : pow(abs(coverage), 0.40);
        blend = pixel.color.a * coverage;
        color = float4(pixel.color.rgb * coverage, (blend.r + blend.g + blend.b) / 3.0);
    }

    Output output;
    output.color = float4(dither(color.rgb, pixel.pos.xy), color.a);
    output.blend = float4(blend, color.a);
    return output;
}

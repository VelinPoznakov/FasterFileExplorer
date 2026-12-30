// Compiled to vertex.dxbc and pixel.dxbc by the test `the_embedded_shaders_match_their_source`.
cbuffer Screen : register(b0) {
    float2 size_in_points;
    float height_in_pixels;
};

Texture2D picture : register(t0);
SamplerState filtering : register(s0);

struct Pixel {
    float4 at : SV_Position;
    float4 color : COLOR;
    float2 uv : TEXCOORD;
};

Pixel vertex_main(float2 pos : POSITION, float2 uv : TEXCOORD, float4 color : COLOR) {
    Pixel p;
    p.at = float4(2.0 * pos.x / size_in_points.x - 1.0, 1.0 - 2.0 * pos.y / size_in_points.y, 0.0, 1.0);
    p.color = color;
    p.uv = uv;
    return p;
}

// The same dithering as in egui_glow, which counts rows from the bottom. Flat colours stay as they are.
float noise(float2 at) {
    return frac(52.9829189 * frac(0.06711056 * at.x + 0.00583715 * at.y));
}

float4 pixel_main(Pixel p) : SV_Target {
    // Colours are multiplied as they are stored (gamma), because only that makes text look right.
    float4 color = p.color * picture.Sample(filtering, p.uv);
    float shift = (noise(float2(p.at.x, height_in_pixels - p.at.y)) - 0.5) * 0.95 / 255.0;
    return float4(color.rgb + shift, color.a);
}

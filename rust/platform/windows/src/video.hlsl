Texture2DArray plane0 : register(t0);
Texture2DArray plane1 : register(t1);
Texture2DArray plane2 : register(t2);
SamplerState linearClamp : register(s0);

cbuffer Video : register(b0) {
    float4 yColumn, uColumn, vColumn;
    float4 offset, crop, control;
    float4 extent, halfTexel;
};

struct Point {
    float4 position : SV_POSITION;
    float2 uv : TEXCOORD0;
};

Point vertex(uint id : SV_VertexID) {
    Point p;
    p.uv = float2((id << 1) & 2, id & 2);
    p.position = float4(p.uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return p;
}

float4 pixel(Point p) : SV_TARGET {
    float2 uv = crop.xy + p.uv / crop.zw;
    if (control.x == 90) uv = float2(uv.y, 1 - uv.x);
    else if (control.x == 180) uv = 1 - uv;
    else if (control.x == 270) uv = float2(1 - uv.y, uv.x);

    // Hardware textures may include macroblock padding after the visible
    // width or height. Clamp to visible pixel centers before interpolation.
    float4 coord = clamp(uv.xyxy * extent, halfTexel, extent - halfTexel);
    float y = plane0.Sample(linearClamp, float3(coord.xy, 0)).r;
    float2 chroma = plane1.Sample(linearClamp, float3(coord.zw, 0)).rg;
    if (control.y > 0) chroma.y = plane2.Sample(linearClamp, float3(coord.zw, 0)).r;
    float3 c = float3(y, chroma) * control.z - offset.xyz;
    return float4(saturate(yColumn.xyz * c.x + uColumn.xyz * c.y + vColumn.xyz * c.z), 1);
}

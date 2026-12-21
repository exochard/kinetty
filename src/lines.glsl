//!HOOK LUMA
//!BIND HOOKED
//!WHEN OUTPUT.w HOOKED.w >
//!DESC Tighten high contrast line edges before upscaling
vec4 hook() {
    vec4 c = HOOKED_tex(HOOKED_pos);
    float l = HOOKED_texOff(vec2(-2, 0)).r;
    float r = HOOKED_texOff(vec2(2, 0)).r;
    float u = HOOKED_texOff(vec2(0, -2)).r;
    float d = HOOKED_texOff(vec2(0, 2)).r;
    vec2 g = abs(vec2(r - l, d - u));
    float edge = smoothstep(0.06, 0.28, max(g.x, g.y));
    float mean = (l + r + u + d) * 0.25;
    float lo = min(min(l,r), min(u,d));
    float hi = max(max(l,r), max(u,d));
    float delta = clamp(0.42 * (c.r - mean), -0.055, 0.055);
    c.r = clamp(c.r + edge * delta, min(lo, c.r), max(hi, c.r));
    return c;
}

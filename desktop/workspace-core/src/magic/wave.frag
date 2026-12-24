#version 100
//_DEFINES_
#if defined(EXTERNAL) || defined(DEBUG_FLAGS)
// Smithay compiles six programs from this file. Magic Cursor only draws the
// Core's own copy of the desktop, without the debug tint, so the programs for
// anything else stay empty. That saves their memory in the graphics driver.
precision mediump float;
void main() {
    gl_FragColor = vec4(0.0);
}
#else
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
uniform sampler2D tex;
uniform float alpha;
varying vec2 v_coords;
uniform vec4 band;
uniform vec4 box_rect;
uniform vec2 screen;
uniform float scale;
uniform float travel;
uniform float follow;
uniform vec4 pointer;
uniform vec4 accent;
uniform float time;
// Where in the endless field this glass was cut out. New for every opening.
uniform vec2 seed;
// The strongest bend, how much of the edge is calm, the size of a patch in
// logical pixels, and how far the glass pulls along the edge.
uniform vec4 look;
// Two swells that wander around the edge, and the push of a drag. Every
// column is a place, from the center of the selection, and a strength.
uniform mat3 swells;

vec2 hash(vec2 cell) {
    vec3 h = fract(vec3(cell.xyx) * vec3(0.1031, 0.1030, 0.0973));
    h += dot(h, h.yzx + 33.33);
    return fract((h.xx + h.yz) * h.zy);
}

// One corner of the field. Its slope turns at a speed of its own, some of
// them backwards, so the glass flows and never comes back to the same shape.
vec2 slope(vec2 cell, vec2 to, float speed) {
    vec2 h = hash(cell);
    float angle = 6.2832 * h.x + time * speed * (2.0 * h.y - 1.0);
    vec2 g = vec2(cos(angle), sin(angle));
    return vec2(dot(g, to), g.x * to.y - g.y * to.x);
}

// Two smooth fields for the price of one, both about -0.7 to 0.7.
vec2 flow(vec2 p, float speed) {
    vec2 cell = floor(p);
    vec2 f = p - cell;
    vec2 e = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    return mix(
        mix(slope(cell, f, speed), slope(cell + vec2(1.0, 0.0), f - vec2(1.0, 0.0), speed), e.x),
        mix(slope(cell + vec2(0.0, 1.0), f - vec2(0.0, 1.0), speed),
            slope(cell + 1.0, f - 1.0, speed), e.x), e.y);
}

float near(vec3 swell, vec2 at, float size) {
    vec2 to = (at - swell.xy) / size;
    return swell.z * exp(-dot(to, to));
}

// Read what lies `bend` away. Glass splits the colors a little, so red
// and blue come from either side. Three reads at most for every pixel.
vec3 glass(vec2 at, vec2 bend, float spread) {
    vec2 split = bend * spread;
    return vec3(
        texture2D(tex, clamp(at + bend - split, 0.0, 1.0)).r,
        texture2D(tex, clamp(at + bend, 0.0, 1.0)).g,
        texture2D(tex, clamp(at + bend + split, 0.0, 1.0)).b);
}

void comet(vec2 offset, vec3 hue, float power) {
    float strength = -travel;
    float speed = max(length(pointer.zw), 0.01);
    vec2 dir = pointer.zw / speed;
    vec2 side = vec2(-dir.y, dir.x);
    float along = dot(offset, -dir);
    float across = dot(offset, side);
    float head = mix(7.0, 16.0, strength);
    float f = clamp(along / ((56.0 + min(speed * 9.0, 200.0)) * strength), 0.0, 1.0);
    float behind_head = smoothstep(-head, head * 1.5, along);
    float q = across / mix(head * 0.9, 2.5, f);
    float tail = behind_head * pow(1.0 - f, 1.4) * exp(-q * q);
    float core = exp(-dot(offset, offset) / (head * head));

    // A glass ball around the head. It enlarges what lies under it, and
    // everything outside its rim stays where it is.
    float r = length(offset) / mix(58.0, 92.0, strength);
    float ball = max(1.0 - r * r, 0.0);
    ball *= ball;
    float rim = (r - 0.8) * 9.0;
    rim = exp(-rim * rim) * (0.55 - 0.45 * along / max(length(offset), 1.0));
    // The tail leaves a wake like a finger in water.
    float wake = exp(-across * across / 900.0) * behind_head * (1.0 - f) * (1.0 - ball);
    vec2 water = flow(vec2(along, across) * 0.021 - vec2(time * 1.3, 0.0) + seed, 3.0);
    vec2 bend = side * (wake * 26.0 * water.x) - dir * (wake * (12.0 + 14.0 * water.y))
        - offset * ball * 0.6;
    vec3 scene = glass(v_coords, bend * power * strength * scale / band.zw, 0.05);

    float glow = (0.82 * tail + 0.7 * core + 0.2 * ball + 0.3 * rim) * strength * power;
    gl_FragColor = vec4(scene * (1.0 - glow * 0.45) + hue * glow
        + (core * 0.5 + rim * 0.12) * strength, 1.0) * alpha;
}

void main() {
    vec2 p = band.xy + band.zw * v_coords;
    vec2 delta = p - pointer.xy;
    vec3 hue = accent.rgb;
    float power = accent.a;
    if (travel < 0.0) {
        comet(delta / scale, hue, power);
        return;
    }
    vec2 half_size = box_rect.zw * 0.5;
    vec2 center = p - box_rect.xy - half_size;
    vec2 q = abs(center) - half_size;
    if (travel < 1.0) {
        if (max(q.x, q.y) < 0.0) discard;
        float r = length(delta);
        vec2 direction = delta / max(1.0, r);
        if (follow > 0.5) {
            float corner = min(24.0 * scale, min(half_size.x, half_size.y));
            vec2 side = max(q + corner, 0.0);
            float distance_to_corner = length(side);
            r = distance_to_corner - corner;
            direction = sign(center) * side / max(distance_to_corner, 0.01);
        }
        float s = (r - pointer.z) / pointer.w;
        if (abs(s) > 2.4) discard;
        float live = 1.0 - smoothstep(0.52, 1.0, travel);
        float opacity = (1.0 - smoothstep(1.7, 2.4, abs(s))) * (1.0 - smoothstep(0.75, 1.0, travel));
        // Here the ring runs ahead, there it falls back and almost fades. The
        // small ripples are only in some places, never evenly along it.
        vec2 water = flow(center / (scale * 520.0) + seed, 1.0);
        water += flow(center / (scale * 190.0) + water * 1.8 + seed.yx, 1.0)
            * smoothstep(-0.15, 0.35, water.x);
        s += 0.6 * water.y;
        float envelope = exp(-s*s) * live * clamp(0.75 + 1.1 * water.x, 0.3, 1.15);
        float bend = sin(s * 2.6) * envelope * 58.0 * scale * power;
        vec2 shift = (direction + 0.8 * water.y * vec2(-direction.y, direction.x)) * bend / screen;
        vec3 behind = glass(vec2(p.x, screen.y - p.y) / screen, vec2(shift.x, -shift.y), 0.05) * (1.0 - 0.17 * alpha);
        float k = (s - 6.0 * scale / pointer.w) * 6.25;
        float crest = exp(-k*k) * live * clamp(0.75 + 1.5 * water.x, 0.2, 1.15);
        vec3 light = hue * envelope * 0.42 + mix(hue, vec3(1.0), 0.45) * crest * 0.5;
        gl_FragColor = vec4(behind * (1.0 - envelope * 0.28) + light * power, 1.0) * (opacity * alpha);
        return;
    }

    // The line stays fixed and everything inside it stays untouched. Outside,
    // light drifts around the edge and the desktop bends as if behind glass.
    float radius = min(4.0 * scale, min(half_size.x, half_size.y));
    q += radius;
    float d = (length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius) / scale;
    // Not at half a pixel, where rounding would decide on each screen alone.
    if (d < -1.4 || d > 130.0) discard;
    float line = 1.0 - smoothstep(0.65, 1.65, abs(d));
    float out_of = max(d, 0.0);
    vec2 at = center / scale;
    vec2 normal = sign(center) * max(q, 0.0);
    normal /= max(length(normal), 0.01);
    // Thick, uneven glass. A slow field says where it is alive and bends the
    // input of a finer one, so no two stretches of the edge look alike. The
    // fields change less away from the edge, which keeps the text in order.
    vec2 foot = at - normal * (out_of * 0.5);
    vec2 slow = flow(foot / (look.z * 2.7) + seed, 0.5);
    vec2 fine = flow(foot / look.z + slow * 1.6 + seed.yx, 0.9);
    float swell = near(swells[0], at, look.z * 1.1) + near(swells[1], at, look.z * 0.8);
    float push = near(swells[2], at, look.z * 1.2);
    float life = smoothstep(look.y - 0.3, look.y + 0.3,
        0.5 + slow.x * 0.8 + fine.x * 0.45 + swell * 0.45 + push * 0.8);
    // The bend and the light grow out of a still picture. Fading a bent copy
    // in over the straight desktop would show every letter twice.
    float grow = smoothstep(1.1, 1.5, travel);
    float fade = (1.0 - smoothstep(0.0, mix(80.0, 130.0, life), d)) * grow;
    // The glass pulls outward and along the edge. It eases out to nothing,
    // slowly enough that no line of text folds over itself.
    float outward = mix(3.0, look.x, life);
    float aside = look.w * life * clamp(slow.y + fine.y * 1.3, -1.0, 1.0);
    vec2 bend = (normal * outward + vec2(-normal.y, normal.x) * aside) * (fade * scale * power);
    vec3 scene = glass(vec2(p.x, screen.y - p.y) / screen, vec2(bend.x, -bend.y) / screen,
        0.02 + 0.035 * life) * (1.0 - 0.17 * alpha);
    // The light is brightest where the glass bends most. A thin bright vein
    // wanders through it, like sun on the floor of a pool.
    float vein = fine.y * 1.6 + slow.y + (34.0 - out_of) / 52.0;
    vein = exp(-vein * vein * 26.0) * life;
    float glow = ((0.22 + 0.44 * life) * exp(-out_of / (16.0 + 44.0 * life))
        + (0.2 + 0.14 * life) * exp(-out_of / 7.0) + 0.15 * vein) * fade * power;
    vec3 color = mix(scene, hue, glow) + mix(hue, vec3(1.0), 0.5 * vein) * glow * 0.3;
    color = mix(color, mix(hue, vec3(1.0), 0.35 + 0.5 * life), line);
    float reveal = smoothstep(1.04, 1.16, travel);
    gl_FragColor = vec4(color, 1.0) * (max(reveal * (1.0 - smoothstep(112.0, 130.0, d)), line) * alpha);
}
#endif

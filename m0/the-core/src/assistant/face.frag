#version 300 es
// The studio from the approved model: eight rectangular lamps and a grey room.
// Each lamp is found along the reflected view ray, so no picture of the room
// has to be loaded. Its edge softens with the roughness of the metal.
precision highp float;
in vec3 n;
in vec3 view;
in vec2 uv;
in vec2 local;
uniform vec3 cap;
uniform vec3 light;
uniform vec4 spark;
uniform float reach;
uniform int mat;
uniform sampler2D brush;
out vec4 color;

const vec3 AT[8] = vec3[8](
    vec3(-3.450,3.600,3.000), vec3(0.000,3.400,-0.550), vec3(3.700,1.500,2.500), vec3(2.400,1.050,-2.100),
    vec3(3.700,-1.700,3.600), vec3(-1.000,-3.400,3.000), vec3(-3.300,2.400,4.000), vec3(1.400,1.700,5.000));
const vec3 ACROSS[8] = vec3[8](
    vec3(0.656,-0.000,0.755), vec3(-1.000,0.000,0.000), vec3(0.560,0.000,-0.829), vec3(-0.659,0.000,-0.753),
    vec3(0.697,0.000,-0.717), vec3(0.949,-0.000,0.316), vec3(0.771,-0.000,0.636), vec3(0.963,0.000,-0.270));
const vec3 UP[8] = vec3[8](
    vec3(0.467,0.786,-0.406), vec3(0.000,0.160,0.987), vec3(-0.264,0.948,-0.178), vec3(-0.235,0.950,0.206),
    vec3(0.224,0.950,0.218), vec3(-0.232,0.681,0.695), vec3(0.267,0.908,-0.324), vec3(-0.084,0.950,-0.300));
const vec2 HALF[8] = vec2[8](
    vec2(1.850,1.100), vec2(2.000,0.225), vec2(0.650,2.200), vec2(0.340,2.100),
    vec2(0.800,1.900), vec2(2.000,0.950), vec2(1.700,0.900), vec2(2.250,1.900));
const vec3 GLOW[8] = vec3[8](
    vec3(7.313,6.874,6.362), vec3(29.178,27.428,25.093), vec3(3.253,3.541,4.118), vec3(20.062,22.201,26.749),
    vec3(3.612,3.360,3.071), vec3(2.386,2.541,3.099), vec3(2.965,2.787,2.668), vec3(0.428,0.385,0.343));
const vec3 ROOM = vec3(0.365, 0.38, 0.42);

vec3 encode(vec3 x) {
    return clamp(1.055 * pow(max(x, vec3(0)), vec3(1.0 / 2.4)) - 0.055, 0.0, 1.0);
}

vec3 reflected(vec3 P, vec3 R, float rough) {
    vec3 sum = ROOM * (0.88 + 0.12 * R.y);
    float spread = 0.02 + 2.1 * rough * rough;
    for (int i = 0; i < 8; i++) {
        vec3 to = AT[i] - P;
        vec3 front = normalize(AT[i]);
        float down = dot(R, front);
        if (down < 0.02) continue;
        float far = dot(to, front) / down;
        vec3 hit = R * far - to;
        vec2 at = abs(vec2(dot(hit, ACROSS[i]), dot(hit, UP[i])));
        vec2 soft = vec2(spread * far);
        vec2 in_lamp = smoothstep(-soft, soft, HALF[i] - at) * min(vec2(1), HALF[i] / soft);
        sum += GLOW[i] * in_lamp.x * in_lamp.y * smoothstep(0.02, 0.2, down);
    }
    return sum;
}

vec3 diffuse(vec3 P, vec3 N) {
    vec3 sum = ROOM * 0.9;
    for (int i = 0; i < 8; i++) {
        vec3 to = AT[i] - P;
        float d2 = dot(to, to);
        to *= inversesqrt(d2);
        float facing = max(dot(N, to), 0.0) * max(dot(normalize(AT[i]), to), 0.0);
        sum += GLOW[i] * (4.0 * HALF[i].x * HALF[i].y * facing / (3.1416 * d2));
    }
    return sum;
}

void main() {
    // Orange burns amber. Another accent burns towards white.
    vec3 lift = vec3(0.6, 0.6, 0.142 + 0.458 * min(2.0 * cap.b, 1.0));
    if (mat == 8) {
        if (uv.y > reach) discard;
        float x = abs(2.0 * uv.x - 1.0);
        float core = exp(-pow(x / 0.49, 4.0));
        float a = min(1.0, 0.59 * exp(-pow(x / 0.67, 2.0)) + 0.82 * exp(-pow(x / 0.61, 4.0)));
        a *= 1.0 - max(0.0, (x - 0.78) / 0.22);
        vec3 glow = min(cap * 1.45 + core * lift, 1.0) * 2.65;
        // The deep edge keeps the line visible on a pale desktop.
        color = vec4(encode(mix(cap * vec3(0.5, 0.64, 0.5), glow, a)) * a, a);
        return;
    }
    if (mat == 9 || mat == 10) {
        float power = mat == 9 ? 1.2 + 0.6 * light.x : 1.75 * light.y;
        color = vec4(encode((cap * 1.45 + lift * 0.7) * power), 1);
        return;
    }
    vec3 N = normalize(n), V = normalize(view), R = reflect(-V, N);
    vec3 P = vec3(0, 0, 8) - view;
    // Base colour, metal and roughness of the eight finishes.
    vec3 base = mat == 0 ? cap : mat == 1 ? cap * 0.47 + 0.004 : mat == 2 ? cap * 1.09 + 0.042
        : mat == 3 ? vec3(0.080, 0.084, 0.122) : mat == 4 ? vec3(0.016, 0.014, 0.024)
        : mat == 5 ? vec3(0.565, 0.565, 0.638) : mat == 6 ? vec3(0.314, 0.328, 0.392)
        : vec3(0.784, 0.784, 0.855);
    vec2 finish = mat == 0 ? vec2(0.88, 0.376 + (texture(brush, uv).r * 0.475 - 0.376) * 0.3) : mat == 1 ? vec2(0.67, 0.37)
        : mat == 2 ? vec2(0.91, 0.185) : mat == 3 ? vec2(0.68, 0.29) : mat == 4 ? vec2(0.15, 0.42)
        : mat == 5 ? vec2(0.84, 0.215) : mat == 6 ? vec2(0.80, 0.29) : vec2(0.18, 0.285);
    // A bevel thinner than a pixel would sparkle. Blur its reflection by how far
    // the normal turns inside the pixel.
    vec3 right = dFdx(N), up = dFdy(N);
    float turn = min(0.5 * (dot(right, right) + dot(up, up)), 0.12);
    finish.y = sqrt(sqrt(finish.y * finish.y * finish.y * finish.y + turn));
    float graze = pow(1.0 - max(dot(N, V), 0.0), 5.0);
    vec3 shine = mix(vec3(0.04), base, finish.x);
    shine += (mat == 0 || mat == 2 ? cap * 0.6 + vec3(0.3, 0.2, 0.06) : vec3(0.75)) * graze * (1.0 - finish.y) * (1.0 - shine);
    vec3 rgb = shine * reflected(P, R, finish.y);
    rgb += base * (1.0 - finish.x) * 0.66 * diffuse(P, N);
    if (mat == 0) rgb += cap * 0.395;
    // The spark warms the metal beside it.
    vec3 to = spark.xyz - P;
    float near = max(dot(N, normalize(to)), 0.0) / (dot(to, to) + 0.004);
    rgb += base * (cap + 0.05) * spark.w * near;
    if (light.z > 0.0) {
        float d = local.x + 0.34 * local.y + 1.65 - 3.3 * light.z;
        float gleam = exp(-150.0 * d * d) + 0.31 * exp(-22.0 * d * d);
        rgb += gleam * (mat == 0 || mat == 2 ? vec3(1, 0.83, 0.5) : vec3(0.5, 0.48, 0.44));
    }
    color = vec4(encode(rgb * 0.87), 1.0);
}

#version 300 es
layout(location=0) in vec3 position;
layout(location=1) in vec3 normal;
layout(location=2) in vec2 tex;
layout(location=3) in vec2 shift;
uniform mat4 model;
uniform float beam;
out vec3 n;
out vec3 view;
out vec2 uv;
out vec2 local;
void main() {
    vec3 p = position / 16384.0 + vec3(shift * (beam / 2048.0), 0.0);
    vec3 world = (model * vec4(p,1.0)).xyz;
    view = vec3(0,0,8) - world;
    n = mat3(model) * normal;
    local = p.xy;
    uv = tex / 8192.0;
    // Smithay samples the top row first.
    gl_Position = vec4(world.xy * vec2(1,-1) * (178.0/36.0), -world.z, view.z);
}

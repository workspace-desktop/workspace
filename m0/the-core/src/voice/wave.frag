#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
varying vec2 v_coords;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif
uniform vec2 size;
uniform vec3 accent;
uniform vec4 motion;
uniform vec3 theme;
uniform vec4 shape;

float line(float y, float width) {
    return 1.0 - smoothstep(width - 0.6, width + 0.6, abs(y));
}

void main() {
    vec2 p = (v_coords - 0.5) * size - shape.xy;
    vec2 halfbox = shape.zw;
    vec2 q = abs(p) - halfbox + 24.0;
    float d = length(max(q,0.0)) + min(max(q.x,q.y),0.0) - 24.0;
    float t = motion.x;
    float level = motion.y;
    float gather = smoothstep(0.0,1.0,motion.z);
    float dark = theme.x;
    vec3 base = mix(vec3(0.99,0.99,1.0), vec3(0.085,0.091,0.12), dark);
    vec3 ink = mix(accent*0.8, mix(accent,vec3(1.0),0.28),dark);
    float energy = motion.w > 1.5 ? mix(level,0.18,gather) : 0.0;
    float pulse = 0.5+0.5*cos(p.x*0.029+p.y*0.03-t*5.0);
    float edge = exp(-abs(d)*0.22);
    vec2 normal = sign(p) * normalize(max(q,0.0)+vec2(0.001));
    vec2 uv = v_coords + normal * (8.0*energy*edge*pulse)/size;
    vec3 scene = texture2D(tex,uv).rgb;
    float inside = 1.0-smoothstep(-0.65,0.65,d);
    vec3 bg = base;
    if (theme.y > 0.0 && d < 1.0) {
        vec2 tap = vec2(7.4,2.4)/size;
        vec2 other = vec2(-2.4,7.4)/size;
        vec3 soft = texture2D(tex,uv-tap).rgb + texture2D(tex,uv+tap).rgb
                  + texture2D(tex,uv-other).rgb + texture2D(tex,uv+other).rgb;
        bg = mix(base,soft*0.25,theme.y*0.30);
    }
    bg += (dark - 0.5) * 0.018 * (1.0 - p.y/halfbox.y);
    float y = p.y - halfbox.y + 31.0;
    if (motion.w > 0.5 && abs(y)<36.0) {
        // The assistant stands at the left. theme.z is the room it takes.
        float left = theme.z * 0.5;
        float x = (p.x - left) / mix(halfbox.x-19.0-left,30.0,gather);
        float env = max(0.0,1.0-x*x);
        if (motion.w < 1.5) {
            bg = mix(bg,ink,line(y,2.0)*(1.0-smoothstep(max(0.02,level),max(0.02,level)+0.01,abs(x))));
        } else if (env > 0.0) {
            float amp = mix(24.0*sqrt(level),5.0,gather)*env;
            float a = y-amp*sin(8.0*x-5.3*t+0.6*sin(3.0*x+2.6*t));
            float b = y+amp*0.75*sin(9.8*x-4.1*t+0.5);
            float c = y-amp*0.54*cos(11.0*x+4.4*t);
            float glint = exp(-18.0*pow(abs(x-0.8*sin(t*2.9)),2.0));
            float ribbon = (1.0-smoothstep(0.0,1.0,a*b))*0.22;
            float glow = exp(-abs(a)*0.18)+0.55*exp(-abs(b)*0.24);
            float mask = smoothstep(0.0,0.32,env);
            bg = mix(bg,accent,mask*(ribbon+glow*0.36)*min(1.0,energy*3.0));
            bg = mix(bg,ink,mask*max(line(c,0.8)*0.42,line(b,1.0)*0.70));
            vec3 tip = mix(ink,vec3(1.0),glint*dark*0.86);
            bg = mix(bg,tip,mask*line(a,1.3+glint*0.75));
        }
    }
    float shadow = 0.32 * exp(-max(d,0.0)*0.27);
    float shine = edge*energy*(0.25+0.75*pulse);
    vec3 outside = mix(scene*(1.0-shadow),accent,shine*0.65);
    vec3 rgb = mix(outside,bg,inside);
    vec3 stroke = mix(mix(vec3(0.0),vec3(1.0),dark),ink,min(1.0,shine*3.0));
    rgb = mix(rgb,stroke,line(d+0.5,0.55)*(0.19+0.78*shine));
    float opacity = 1.0-smoothstep(8.0,11.0,d);
    gl_FragColor = vec4(rgb,1.0) * (opacity*alpha);
}

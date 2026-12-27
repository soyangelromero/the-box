// Draws a picture between two, at some moment from 0 to 1: every block near a point proposes
// where it came from, and those on which both pictures agree weigh the most.
uniform sampler2D first;
uniform sampler2D second;
uniform sampler2D guess;
uniform sampler2D written;
uniform vec2 target;
uniform vec2 full;
uniform float moment;
#ifdef CHROMA
uniform sampler2D first_chroma;
uniform sampler2D second_chroma;
out vec2 value;
#else
out float value;
#endif

void main() {
    vec2 uv = gl_FragCoord.xy / target;
    vec2 grid = vec2(textureSize(guess, 0));
    // The movement is known where things are halfway, not at this moment.
    vec2 middle = uv;
    if (abs(moment - 0.5) > 0.01) {
        middle += texture(guess, uv).xy * (0.5 - moment) / full;
    }
    vec2 place = middle * grid - 0.5;
    vec2 part = fract(place);
    vec2 corner = (floor(place) + 1.0) / grid;
    // Bottom left, bottom right, top right and top left, as gathered.
    vec4 across = textureGather(guess, corner, 0);
    vec4 along = textureGather(guess, corner, 1);
    vec4 near = vec4((1.0 - part.x) * part.y, part.x * part.y, part.x * (1.0 - part.y),
        (1.0 - part.x) * (1.0 - part.y)) + 0.01;
    vec4 apart = max(abs(across - across.x), abs(along - along.x));
    // Most of the picture moves as one, and there one proposal is enough.
    bool together = max(max(apart.y, apart.z), apart.w) < 2.0;
    int blocks = 4;
    vec4 lights = vec4(0.0);
    if (together) {
        blocks = 1;
        across.x = dot(across, near) / 1.04;
        along.x = dot(along, near) / 1.04;
        near.x = 1.0;
    } else {
        lights = textureGather(guess, corner, 3);
    }

    // Text and markers over the game stay put while the rest moves.
    // With the world almost still there is nothing to tell apart, and a
    // window or a lamp would pass for text.
    float fastest = sqrt(max(max(dot(vec2(across.x, along.x), vec2(across.x, along.x)),
        dot(vec2(across.y, along.y), vec2(across.y, along.y))),
        max(dot(vec2(across.z, along.z), vec2(across.z, along.z)),
        dot(vec2(across.w, along.w), vec2(across.w, along.w)))));
    float moving = smoothstep(3.0, 8.0, fastest);
    float fixed_here = texture(written, uv).r * moving;
    vec4 seen = vec4(0.0);
    float weights = 0.0;
    vec2 motion_seen = vec2(1.0);
    for (int i = 0; i <= blocks; i++) {
        vec2 motion = vec2(0.0);
        float weight = 0.15 + 40.0 * fixed_here;
        if (i < blocks) {
            motion = vec2(across[i], along[i]);
            weight = near[i];
        } else if (together && dot(motion_seen, motion_seen) < 0.25) {
            break;
        }
        motion_seen = motion;
        vec2 from = uv - motion * moment / full;
        vec2 to = uv + motion * (1.0 - moment) / full;
        float before = texture(first, from).r;
        float after = texture(second, to).r;
        float gap = abs(before - after) * 255.0;
        // A block that leaves the screen has nothing to compare with.
        vec2 inside = step(vec2(0.0), from) * step(from, vec2(1.0));
        vec2 inside_to = step(vec2(0.0), to) * step(to, vec2(1.0));
        float in_first = inside.x * inside.y;
        float in_second = inside_to.x * inside_to.y;
        if (i < blocks) {
            // Neither has the world that is behind the text.
            in_first *= 1.0 - texture(written, from).g * moving;
            in_second *= 1.0 - texture(written, to).g * moving;
        }
        float share = moment;
        if (min(in_first, in_second) < 0.5) {
            share = in_second / max(in_first + in_second, 0.001);
            weight *= 0.02 + 0.5 * max(in_first, in_second);
            gap = min(gap, 3.0);
        }
        weight /= 1.0 + gap * gap * 0.05;
        // A light that goes from one to the other shines over the rest.
        if (i < blocks) {
            weight *= 1.0 + 12.0 * lights[i] * min(before, after);
        }
#ifdef CHROMA
        vec2 seen_here = mix(texture(first_chroma, from).rg, texture(second_chroma, to).rg, share);
        seen += vec4(seen_here, 0.0, 0.0) * weight;
#else
        seen.r += mix(before, after, share) * weight;
#endif
        weights += weight;
    }
#ifdef CHROMA
    value = seen.rg / weights;
#else
    value = seen.r / weights;
#endif
}

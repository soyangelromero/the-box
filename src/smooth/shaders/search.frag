// Finds how each block moved from the first picture to the second. Vectors are
// in pixels of the full picture.
//
// Most of the search looks for where each block of the second came from: seen
// from halfway, a wall over a wall fits as well as a window over itself, and
// the window would vanish. Only the last touch is given from halfway.
uniform sampler2D first;
uniform sampler2D second;
uniform sampler2D guess;
uniform sampler2D past;
uniform vec2 target;
uniform vec2 full;
uniform float unit;
uniform float smoothness;
out vec4 field;

// Spread like the queens of a chessboard, so eight reads cover the block.
#define SAMPLES 8
const vec2 places[SAMPLES] = vec2[](vec2(-1.75, -0.25), vec2(-1.25, 1.25), vec2(-0.75, -1.25),
    vec2(-0.25, 0.25), vec2(0.25, 1.75), vec2(0.75, -0.75), vec2(1.25, 0.75), vec2(1.75, -1.75));

vec2 uv;
vec2 centre;
#ifdef ARRIVED
vec2 here[SAMPLES];
const float BEFORE = 1.0;
#else
const float BEFORE = 0.5;
#endif

vec2 later(int i, vec2 at) {
#ifdef ARRIVED
    return here[i];
#else
    return texture(second, at).rg;
#endif
}

float mismatch(vec2 motion) {
    vec2 back = motion * BEFORE / full;
    vec2 ahead = motion * (1.0 - BEFORE) / full;
    vec2 step = unit / full;
    float total = 0.0;
    for (int i = 0; i < SAMPLES; i++) {
        vec2 at = uv + places[i] * SPREAD * step;
        vec2 before = texture(first, at - back).rg;
        vec2 after = later(i, at + ahead);
        // Dark over dark fits as well as a light over itself, but only one of
        // them tells where the light went.
        total += abs(before.r - after.r) - 0.35 * min(before.g, after.g);
    }
    return total * 255.0 / float(SAMPLES)
        + smoothness * length(motion - centre) / unit;
}

#ifdef ARRIVED
// How easy to tell apart the block is.
float extra(vec2 motion) {
    float middle = 0.0;
    for (int i = 0; i < SAMPLES; i++) {
        middle += here[i].r / float(SAMPLES);
    }
    float total = 0.0;
    for (int i = 0; i < SAMPLES; i++) {
        total += abs(here[i].r - middle);
    }
    return total * 255.0 / float(SAMPLES);
}
#else
// How much of a light goes along with this movement.
float extra(vec2 motion) {
    float most = 0.0;
    vec2 half_way = motion * 0.5 / full;
    for (int i = 0; i < SAMPLES; i++) {
        vec2 at = uv + places[i] * SPREAD * unit / full;
        most = max(most, min(texture(first, at - half_way).g, texture(second, at + half_way).g));
    }
    return most;
}
#endif

void consider(vec2 motion, inout vec3 best) {
    float cost = mismatch(motion);
    if (cost < best.z) {
        best = vec3(motion, cost);
    }
}

void main() {
    uv = gl_FragCoord.xy / target;
#ifdef ARRIVED
    for (int i = 0; i < SAMPLES; i++) {
        here[i] = texture(second, uv + places[i] * SPREAD * unit / full).rg;
    }
#endif
#ifdef COARSE
    centre = vec2(0.0);
    vec3 best = vec3(0.0, 0.0, mismatch(vec2(0.0)) - 0.5);
    for (int y = -REACH_Y; y <= REACH_Y; y++) {
        for (int x = -REACH_X; x <= REACH_X; x++) {
            consider(vec2(x, y) * unit, best);
        }
    }
    // Things tend to go on as they were, here or coming from close by.
    best.z += 1.0;
    for (int y = -1; y <= 1; y++) {
        for (int x = -2; x <= 2; x++) {
            centre = texture(past, uv + vec2(x, y) * unit / full).rg;
            consider(centre, best);
        }
    }
    centre = best.xy;
#else
    vec2 near = 1.0 / vec2(textureSize(guess, 0));
    centre = texture(guess, uv).rg;
    vec3 best = vec3(centre, mismatch(centre));
    consider(texture(guess, uv + near * vec2(1.0, 0.0)).rg, best);
    consider(texture(guess, uv - near * vec2(1.0, 0.0)).rg, best);
    consider(texture(guess, uv + near * vec2(0.0, 1.0)).rg, best);
    consider(texture(guess, uv - near * vec2(0.0, 1.0)).rg, best);
    consider(texture(past, uv).rg, best);
    consider(vec2(0.0), best);
#endif
    if (best.z < ENOUGH) {
        field = vec4(best.xy, max(best.z, 0.0), extra(best.xy));
        return;
    }
    float reach = unit;
    for (int round = 0; round < ROUNDS; round++) {
        vec2 from = best.xy;
        consider(from + vec2(reach, 0.0), best);
        consider(from - vec2(reach, 0.0), best);
        consider(from + vec2(0.0, reach), best);
        consider(from - vec2(0.0, reach), best);
        reach *= 0.5;
    }
    field = vec4(best.xy, max(best.z, 0.0), extra(best.xy));
}

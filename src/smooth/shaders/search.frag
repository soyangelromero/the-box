// Finds how each block moved from the first picture to the second, seen from
// the moment halfway between both. Vectors are in pixels of the full picture.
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

float mismatch(vec2 motion) {
    vec2 half_way = motion * 0.5 / full;
    vec2 step = unit / full;
    float total = 0.0;
    for (int i = 0; i < SAMPLES; i++) {
        vec2 at = uv + places[i] * SPREAD * step;
        vec2 before = texture(first, at - half_way).rg;
        vec2 after = texture(second, at + half_way).rg;
        // Dark over dark fits as well as a light over itself, but only one of
        // them tells where the light went.
        total += abs(before.r - after.r) - 0.35 * min(before.g, after.g);
    }
    return total * 255.0 / float(SAMPLES)
        + smoothness * length(motion - centre) / unit;
}

// How much of a light goes along with this movement.
float light(vec2 motion) {
    float most = 0.0;
    // Only the finest search is used to draw.
    if (unit > 4.5) {
        return most;
    }
    vec2 half_way = motion * 0.5 / full;
    for (int i = 0; i < SAMPLES; i++) {
        vec2 at = uv + places[i] * SPREAD * unit / full;
        most = max(most, min(texture(first, at - half_way).g, texture(second, at + half_way).g));
    }
    return most;
}

void consider(vec2 motion, inout vec3 best) {
    float cost = mismatch(motion);
    if (cost < best.z) {
        best = vec3(motion, cost);
    }
}

void main() {
    uv = gl_FragCoord.xy / target;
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
        field = vec4(best.xy, max(best.z, 0.0), light(best.xy));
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
    field = vec4(best.xy, max(best.z, 0.0), light(best.xy));
}

// Finds what the game writes over the picture: its edges stay at the very same
// place while the world moves behind, even through a see-through box.
uniform sampler2D first;
uniform sampler2D second;
uniform sampler2D past;
uniform vec2 full;
uniform vec2 target;
out vec4 value;

const float EDGE = 0.1;

void main() {
    ivec2 cell = ivec2(gl_FragCoord.xy);
    ivec2 corner = cell * 8;
    float still = 0.0;
    float moved = 0.0;
    for (int y = 0; y < 8; y += 2) {
        for (int x = 0; x < 8; x += 2) {
            // The four pixels, going round.
            vec2 at = (vec2(corner + ivec2(x, y)) + 1.0) / full;
            vec4 a = textureGather(first, at);
            vec4 b = textureGather(second, at);
            vec4 edge = a - a.yzwx;
            vec4 now = b - b.yzwx;
            vec4 strong = max(abs(edge), abs(now));
            vec4 is_edge = step(EDGE, strong);
            vec4 same = is_edge * step(abs(edge - now), strong * 0.3);
            still += dot(same, vec4(1.0));
            moved += dot(is_edge - same, vec4(1.0));
        }
    }
    // Twice in a row, as anything can match once by chance.
    float before = texelFetch(past, cell, 0).r;
    float found = 0.5 * before;
    if (still >= 3.0 && still > moved) {
        found = min(before + 0.5, 1.0);
    } else if (moved > 0.0) {
        found = 0.2 * before;
    }
    value = vec4(found, 0.0, 0.0, 1.0);
}

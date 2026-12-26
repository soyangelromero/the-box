// How much each area differs between two pictures: average and peak.
uniform sampler2D first;
uniform sampler2D second;
uniform vec2 target;
out vec4 color;
void main() {
    vec2 uv = gl_FragCoord.xy / target;
    float total = 0.0;
    float peak = 0.0;
    for (int y = 0; y < 4; y++) {
        for (int x = 0; x < 4; x++) {
            vec2 at = uv + (vec2(x, y) - 1.5) * 0.25 / target;
            float gap = abs(texture(first, at).r - texture(second, at).r);
            total += gap;
            peak = max(peak, gap);
        }
    }
    color = vec4(min(total / 16.0 * 8.0, 1.0), min(peak * 4.0, 1.0), 0.0, 1.0);
}

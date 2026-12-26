// Keeps, among each block and its neighbours, the vector closest to the rest.
uniform sampler2D guess;
uniform vec2 target;
out vec4 field;
void main() {
    ivec2 at = ivec2(gl_FragCoord.xy);
    ivec2 last = ivec2(target) - 1;
    vec4 near[9];
    for (int i = 0; i < 9; i++) {
        near[i] = texelFetch(guess, clamp(at + ivec2(i % 3, i / 3) - 1, ivec2(0), last), 0);
    }
    float least = 1e9;
    vec4 chosen = near[4];
    for (int i = 0; i < 9; i++) {
        float total = i == 4 ? -2.0 : 0.0;
        for (int j = 0; j < 9; j++) {
            total += min(length(near[i].xy - near[j].xy), 32.0) / (1.0 + 0.2 * near[j].z);
        }
        if (total < least) {
            least = total;
            chosen = near[i];
        }
    }
    field = vec4(chosen.xy, near[4].z, chosen.w);
}

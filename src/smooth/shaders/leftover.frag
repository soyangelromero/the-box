// What still differs in each area after following every movement.
uniform sampler2D guess;
uniform vec2 target;
out vec4 color;
void main() {
    vec2 uv = gl_FragCoord.xy / target;
    float total = 0.0;
    for (int y = 0; y < 4; y++) {
        for (int x = 0; x < 4; x++) {
            total += texture(guess, uv + (vec2(x, y) - 1.5) * 0.25 / target).z;
        }
    }
    color = vec4(min(total / 16.0 / 64.0, 1.0), 0.0, 0.0, 1.0);
}

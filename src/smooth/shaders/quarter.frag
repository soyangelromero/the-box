// Averages 4x4 texels with four bilinear reads.
uniform sampler2D image;
uniform vec2 target;
out float value;
void main() {
    vec2 uv = gl_FragCoord.xy / target;
    vec2 step = 0.25 / target;
    value = 0.25 * (texture(image, uv + step * vec2(-1.0, -1.0)).r
        + texture(image, uv + step * vec2(1.0, -1.0)).r
        + texture(image, uv + step * vec2(-1.0, 1.0)).r
        + texture(image, uv + step * vec2(1.0, 1.0)).r);
}

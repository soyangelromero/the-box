// Takes in the box around the text: how sure it is here, and close to here.
uniform sampler2D image;
uniform vec2 target;
out vec4 value;

void main() {
    ivec2 cell = ivec2(gl_FragCoord.xy);
    ivec2 last = textureSize(image, 0) - 1;
    float here = smoothstep(0.4, 0.9, texelFetch(image, cell, 0).r);
    float close = here;
    for (int y = -2; y <= 2; y++) {
        for (int x = -2; x <= 2; x++) {
            ivec2 at = clamp(cell + ivec2(x, y), ivec2(0), last);
            close = max(close, smoothstep(0.4, 0.9, texelFetch(image, at, 0).r));
        }
    }
    value = vec4(close, here, 0.0, 1.0);
}

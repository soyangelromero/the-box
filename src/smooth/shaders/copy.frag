// Plain copy, or a bilinear reduction to half when the target is smaller.
uniform sampler2D image;
uniform vec2 target;
out vec4 color;
void main() {
    color = texture(image, gl_FragCoord.xy / target);
}

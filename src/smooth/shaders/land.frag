// Each block also reaches a little around it, behind any other, so no gaps are left.
flat in vec4 field;
flat in float place;
out vec4 value;

void main() {
    vec2 off = abs(gl_PointCoord - 0.5) * WIDE;
    gl_FragDepth = place + AROUND * max(max(off.x, off.y) - 0.5, 0.0);
    value = field;
}

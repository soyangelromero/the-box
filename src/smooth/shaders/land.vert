// Carries each block of the second picture to where it was halfway.
uniform sampler2D arrived;
uniform vec2 target;
uniform vec2 full;
flat out vec4 field;
flat out float place;

void main() {
    ivec2 grid = textureSize(arrived, 0);
    ivec2 cell = ivec2(gl_VertexID % grid.x, gl_VertexID / grid.x);
    field = texelFetch(arrived, cell, 0);
    vec2 at = (vec2(cell) + 0.5) / vec2(grid) - field.xy * 0.5 / full;
    // Where two meet, the one that fits and stands out goes in front.
    place = clamp(0.5 + (field.z - CLEAR * field.w) / 512.0, 0.05, 0.9);
    gl_Position = vec4(at * 2.0 - 1.0, 0.0, 1.0);
    gl_PointSize = WIDE;
}

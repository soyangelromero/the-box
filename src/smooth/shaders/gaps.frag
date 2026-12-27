// What is halfway where nothing seems to arrive: whatever goes by closest.
uniform sampler2D arrived;
uniform vec2 target;
uniform vec2 full;
out vec4 value;

void main() {
    vec2 uv = gl_FragCoord.xy / target;
    vec4 field = texture(arrived, uv);
    field = texture(arrived, uv + field.xy * 0.5 / full);
    value = texture(arrived, uv + field.xy * 0.5 / full);
}

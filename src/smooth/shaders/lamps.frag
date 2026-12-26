// The brightness, together with how much each spot shines over what surrounds
// it. A light is small, and averaged away it could be lost on the way.
uniform sampler2D image;
#ifdef FIRST
uniform sampler2D around;
#else
uniform sampler2D finer;
#endif
uniform vec2 target;
out vec4 value;

void main() {
    ivec2 at = ivec2(gl_FragCoord.xy);
    float here = texelFetch(image, at, 0).r;
#ifdef FIRST
    float dark = texture(around, gl_FragCoord.xy / target).r;
    float shine = clamp((here - 1.3 * dark - 0.1) * 1.5, 0.0, 1.0);
#else
    vec4 four = textureGather(finer, gl_FragCoord.xy / target, 1);
    float shine = max(max(four.x, four.y), max(four.z, four.w));
#endif
    value = vec4(here, shine, 0.0, 1.0);
}

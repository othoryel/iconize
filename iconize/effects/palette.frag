#version 440
layout(location = 0) in vec2 qt_TexCoord0;
layout(location = 0) out vec4 fragColor;
layout(std140, binding = 0) uniform buf {
    mat4 qt_Matrix;
    float qt_Opacity;
    vec4 ink0;
    vec4 ink1;
    vec4 ink2;
    vec4 ink3;
    vec4 ink4;
    float intervals;
    float discrete;
};
layout(binding = 1) uniform sampler2D source;

vec4 mapped(vec4 p) {
    // Qt supplies premultiplied samples. Classify their unassociated colour,
    // then restore coverage before combining samples across a contour.
    vec3 c = p.rgb / max(p.a, 0.00001);
    float y = dot(c, vec3(0.2126, 0.7152, 0.0722));
    if (discrete > 0.5 && intervals < 1.5)
        y = mix(y, min(c.r, min(c.g, c.b)), 0.4);
    float t = clamp(y, 0.0, 1.0) * intervals;
    if (discrete > 0.5) t = floor(t + 0.5);
    vec3 rgb = mix(ink0.rgb, ink1.rgb, min(t, 1.0));
    rgb = mix(rgb, ink2.rgb, clamp(t - 1.0, 0.0, 1.0));
    rgb = mix(rgb, ink3.rgb, clamp(t - 2.0, 0.0, 1.0));
    rgb = mix(rgb, ink4.rgb, clamp(t - 3.0, 0.0, 1.0));
    return vec4(rgb * p.a, p.a);
}

void main() {
    // Use the onscreen pixel footprint even while the dock zooms.
    vec2 dx = dFdx(qt_TexCoord0);
    vec2 dy = dFdy(qt_TexCoord0);
    vec4 pixel = vec4(0.0);
    for (int j = 0; j < 4; ++j) {
        for (int i = 0; i < 4; ++i) {
            vec2 uv = qt_TexCoord0 + ((float(i)-1.5)*dx + (float(j)-1.5)*dy) * 0.25;
            pixel += mapped(texture(source, uv));
        }
    }
    fragColor = pixel * (qt_Opacity / 16.0);
}

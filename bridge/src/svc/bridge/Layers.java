package svc.bridge;

import static org.lwjgl.opengl.GL45C.*;
import java.nio.ByteBuffer;
import org.lwjgl.opengl.*;
import org.lwjgl.system.MemoryUtil;

/** Images that live in SVCraft's memory on the card. We copy Minecraft's picture into them; nothing goes through main memory. */
final class Layers {
    private static final String DISTANCE = """
        #version 330
        #extension GL_ARB_compute_shader : require
        #extension GL_ARB_shader_image_load_store : require
        #extension GL_ARB_shading_language_420pack : require
        #extension GL_ARB_explicit_uniform_location : require
        layout(local_size_x = 8, local_size_y = 8) in;
        layout(binding = 15) uniform sampler2D depth;
        layout(r32f, binding = 0) writeonly uniform image2D result;
        layout(location = 0) uniform vec2 p;                      // the two depth numbers of the projection
        void main() {
            ivec2 at = ivec2(gl_GlobalInvocationID.xy);
            float d = texelFetch(depth, at, 0).r;
            imageStore(result, at, vec4(d >= 1.0 ? 0.0 : max((2.0 * d - 1.0 + p.x) / p.y, 1e-7)));
        }""";
    private int gen, program; private int[] mem = {}, tex = {};
    int w, h;

    boolean ready(Shared s) {
        int g = s.m.getInt(Shared.GEN);
        if (g == gen) return tex.length > 0;
        gen = g; free();
        if (g == 0) return false;
        w = s.m.getInt(Shared.W); h = s.m.getInt(Shared.H); long size = s.m.getLong(Shared.SIZE), dsize = s.m.getLong(Shared.DSIZE);
        if (!GL.getCapabilities().GL_EXT_memory_object_win32) { System.err.println("[svcraft] this driver cannot share images"); return false; }
        GLCapabilities c = GL.getCapabilities();                   // Minecraft's context says 3.3, the newer parts are there as extensions
        if (!(c.GL_ARB_direct_state_access && c.GL_ARB_copy_image && c.GL_ARB_compute_shader && c.GL_ARB_shader_image_load_store && c.GL_ARB_shading_language_420pack && c.GL_ARB_explicit_uniform_location)) { System.err.println("[svcraft] this driver lacks something SVCraft needs"); return false; }
        while (glGetError() != 0) { }
        if (program == 0 && (program = build()) == 0) return false;
        mem = new int[9]; tex = new int[9];                       // slot * 2 + layer, then the slots' distances
        for (int i = 0; i < 9; i++) {
            mem[i] = EXTMemoryObject.glCreateMemoryObjectsEXT();
            EXTMemoryObject.glMemoryObjectParameteriEXT(mem[i], EXTMemoryObject.GL_DEDICATED_MEMORY_OBJECT_EXT, 1);
            ByteBuffer name = MemoryUtil.memUTF16("Local\\svcraft_" + g + "_" + i, true);
            EXTMemoryObjectWin32.nglImportMemoryWin32NameEXT(mem[i], i < 6 ? size : dsize, EXTMemoryObjectWin32.GL_HANDLE_TYPE_OPAQUE_WIN32_EXT, MemoryUtil.memAddress(name));
            MemoryUtil.memFree(name);
            tex[i] = glCreateTextures(GL_TEXTURE_2D);
            EXTMemoryObject.glTextureStorageMem2DEXT(tex[i], 1, i < 6 ? GL_RGBA8 : GL_R32F, w, h, mem[i], 0);
        }
        int e = glGetError();
        System.out.println("[svcraft] shared images " + w + "x" + h + " generation " + g + (e == 0 ? " ready" : " FAILED, GL error " + e));
        if (e != 0) { free(); return false; }
        return true;
    }
    void copy(int from, int slot, int layer) { glCopyImageSubData(from, GL_TEXTURE_2D, 0, 0, 0, 0, tex[slot * 2 + layer], GL_TEXTURE_2D, 0, 0, 0, 0, w, h, 1); }
    /** 1 / distance of every pixel of layer 0. Texture place 15 is one Minecraft never uses, so only the program has to be put back. */
    void distances(int depth, int slot, float a, float b) {
        int was = glGetInteger(GL_CURRENT_PROGRAM);
        glBindTextureUnit(15, depth); glBindSampler(15, 0);
        glBindImageTexture(0, tex[6 + slot], 0, false, 0, GL_WRITE_ONLY, GL_R32F);
        glUseProgram(program); glUniform2f(0, a, b);
        glMemoryBarrier(GL_FRAMEBUFFER_BARRIER_BIT | GL_TEXTURE_FETCH_BARRIER_BIT);
        glDispatchCompute((w + 7) / 8, (h + 7) / 8, 1);
        glMemoryBarrier(GL_ALL_BARRIER_BITS);
        glUseProgram(was); glBindTextureUnit(15, 0);
    }
    private int pack; private boolean asked;
    /** Minecraft's light picture, 16 x 16. What was asked for a tick ago is ready now, so nothing waits. */
    void light(int id, Shared s) {
        int was = glGetInteger(GL_PIXEL_PACK_BUFFER_BINDING);
        if (pack == 0) { pack = glCreateBuffers(); glNamedBufferData(pack, 1024, GL_STREAM_READ); }
        if (asked) { ByteBuffer b = s.m.duplicate(); b.position(Shared.LIGHT).limit(Shared.LIGHT + 1024); glGetNamedBufferSubData(pack, 0, b); s.done(); s.m.putInt(Shared.LIT, 1); }
        glBindBuffer(GL_PIXEL_PACK_BUFFER, pack);
        glPixelStorei(GL_PACK_ROW_LENGTH, 0);
        nglGetTextureImage(id, 0, GL_RGBA, GL_UNSIGNED_BYTE, 1024, 0);
        glBindBuffer(GL_PIXEL_PACK_BUFFER, was); asked = true;
    }
    private static int build() {
        int s = glCreateShader(GL_COMPUTE_SHADER), p = glCreateProgram();
        glShaderSource(s, DISTANCE); glCompileShader(s); glAttachShader(p, s); glLinkProgram(p);
        if (glGetProgrami(p, GL_LINK_STATUS) == 0) { System.err.println("[svcraft] distance shader: " + glGetShaderInfoLog(s) + glGetProgramInfoLog(p)); glDeleteProgram(p); p = 0; }
        glDeleteShader(s);
        return p;
    }
    /** The picture must be finished before SVCraft may show it. */
    static void finish() { long f = glFenceSync(GL_SYNC_GPU_COMMANDS_COMPLETE, 0); glClientWaitSync(f, GL_SYNC_FLUSH_COMMANDS_BIT, 20_000_000L); glDeleteSync(f); }
    private void free() { for (int t : tex) if (t != 0) glDeleteTextures(t); for (int o : mem) if (o != 0) EXTMemoryObject.glDeleteMemoryObjectsEXT(o); tex = new int[0]; mem = new int[0]; }
}

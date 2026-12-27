package svc.bridge;

import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import net.minecraft.*;

/** Writes down what SVCraft must know about the blocks, measured in the running game. That way nothing of the game's own files has to come with SVCraft. */
final class Data {
    /** Block states of 1.21.11 itself. More means a mod added blocks, which SVCraft cannot draw yet. */
    static final int STATES = 29671;

    static int states() { return class_2248.field_10651.method_10204(); }

    static void write(Path dir) throws IOException {
        Path done = dir.resolve("done");
        if (Files.exists(done)) return;
        Files.createDirectories(dir);
        Files.write(dir.resolve("blocks.json"), blocks().getBytes(StandardCharsets.UTF_8));
        Files.write(dir.resolve("physics.bin"), physics());
        Files.writeString(done, "");
    }
    @SuppressWarnings({"unchecked", "rawtypes"})
    private static String blocks() {
        StringBuilder s = new StringBuilder(1 << 22).append('{'); boolean first = true;
        for (class_2248 b : class_7923.field_41175) {
            if (!first) s.append(",\n"); first = false;
            s.append('"').append(class_7923.field_41175.method_10221(b)).append("\":{\"definition\":{\"type\":\"").append(b instanceof class_2389 ? "minecraft:pane" : "minecraft:block").append("\"},\"states\":[");
            class_2680 usual = b.method_9564();
            boolean one = true;
            for (class_2680 t : b.method_9595().method_11662()) {
                if (!one) s.append(','); one = false;
                s.append("{\"id\":").append(class_2248.field_10651.method_10206(t));
                if (t == usual) s.append(",\"default\":true");
                s.append(",\"properties\":{"); boolean p = true;
                for (class_2769 q : t.method_28501()) { if (!p) s.append(','); p = false; s.append('"').append(q.method_11899()).append("\":\"").append(q.method_11901(t.method_11654(q))).append('"'); }
                s.append("}}");
            }
            s.append("]}");
        }
        return s.append('}').toString();
    }
    /** One record per state, layout as in crates/assets/src/physics.rs. */
    private static byte[] physics() throws IOException {
        var states = class_2248.field_10651; int n = states.method_10204();
        class_1922 nowhere = class_2682.field_12294; class_2338 zero = class_2338.field_10980;
        class_2350[] dirs = {class_2350.field_11033, class_2350.field_11036, class_2350.field_11043, class_2350.field_11035, class_2350.field_11039, class_2350.field_11034};
        ByteArrayOutputStream bytes = new ByteArrayOutputStream(1 << 21); DataOutputStream out = new DataOutputStream(bytes);
        out.writeBytes("SVPH"); out.writeInt(1); out.writeInt(n);
        for (int id = 0; id < n; id++) {
            class_2680 s = states.method_10200(id); int hides = 0, same = 0;
            for (int d = 0; d < 6; d++) {
                if (s.method_26225() && class_2248.method_9614(s.method_26173(dirs[d]))) hides |= 1 << d;
                if (s.method_26187(s, dirs[d])) same |= 1 << d;
            }
            int flags = (s.method_26210(nowhere, zero) < 1 ? 1 : 0) | (s.method_26216() ? 2 : 0) | (s.method_49228() ? 4 : 0);
            out.writeByte(s.method_26213()); out.writeByte(s.method_26193()); out.writeByte(hides); out.writeByte(same); out.writeByte(flags);
            List<class_238> boxes = s.method_26220(nowhere, zero).method_1090(); out.writeByte(boxes.size());
            class_243 o = (flags & 4) != 0 ? s.method_26226(zero) : class_243.field_1353;     // take the position's offset back out
            for (class_238 b : boxes) {
                out.writeFloat((float) (b.field_1323 - o.field_1352)); out.writeFloat((float) (b.field_1322 - o.field_1351)); out.writeFloat((float) (b.field_1321 - o.field_1350));
                out.writeFloat((float) (b.field_1320 - o.field_1352)); out.writeFloat((float) (b.field_1325 - o.field_1351)); out.writeFloat((float) (b.field_1324 - o.field_1350));
            }
        }
        return bytes.toByteArray();
    }
}

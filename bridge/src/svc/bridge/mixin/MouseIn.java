package svc.bridge.mixin;
import net.minecraft.*; import org.spongepowered.asm.mixin.Mixin; import org.spongepowered.asm.mixin.gen.Invoker;
@Mixin(class_312.class) public interface MouseIn { @Invoker("method_1601") void svb$button(long w, class_11910 b, int action); @Invoker("method_1600") void svb$move(long w, double x, double y); @Invoker("method_1598") void svb$scroll(long w, double x, double y); }

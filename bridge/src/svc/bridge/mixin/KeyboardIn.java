package svc.bridge.mixin;
import net.minecraft.*; import org.spongepowered.asm.mixin.Mixin; import org.spongepowered.asm.mixin.gen.Invoker;
@Mixin(class_309.class) public interface KeyboardIn { @Invoker("method_1466") void svb$key(long w, int action, class_11908 k); @Invoker("method_1457") void svb$char(long w, class_11905 c); }

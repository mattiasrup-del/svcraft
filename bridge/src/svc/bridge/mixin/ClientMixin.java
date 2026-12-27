package svc.bridge.mixin;
import net.minecraft.*; import org.spongepowered.asm.mixin.Mixin; import org.spongepowered.asm.mixin.injection.*; import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable; import svc.bridge.Bridge;
@Mixin(class_310.class) public class ClientMixin {
    @Inject(method = "method_1569", at = @At("HEAD"), cancellable = true) private void svb$focus(CallbackInfoReturnable<Boolean> r) { if (Bridge.on()) r.setReturnValue(true); }   // SVCraft's window has the focus
}

package svc.bridge.mixin;
import net.minecraft.*; import org.joml.Matrix4f; import org.spongepowered.asm.mixin.Mixin; import org.spongepowered.asm.mixin.injection.*; import org.spongepowered.asm.mixin.injection.callback.CallbackInfo; import svc.bridge.Bridge;
// Late order (2000): other mods' drawing at the same places comes before the copy.
@Mixin(value = class_757.class, priority = 2000) public class GameRendererMixin {
    @Inject(method = "method_3192", at = @At("HEAD")) private void svb$start(class_9779 t, boolean world, CallbackInfo ci) { Bridge.frame(); }
    @Inject(method = "method_3188", at = @At("HEAD")) private void svb$world(class_9779 t, CallbackInfo ci) { Bridge.worldStart(); }
    @Inject(method = "method_3172", at = @At("HEAD")) private void svb$hand(float delta, boolean sleeping, Matrix4f m, CallbackInfo ci) { Bridge.worldDone((class_757) (Object) this, delta); }
    @Inject(method = {"method_3186", "method_3198"}, at = @At("HEAD"), cancellable = true) private void svb$steady(class_4587 m, float delta, CallbackInfo ci) { if (Bridge.steady()) ci.cancel(); }
    @Inject(method = "method_3192", at = @At("RETURN")) private void svb$done(class_9779 t, boolean world, CallbackInfo ci) { Bridge.frameDone(); }
}

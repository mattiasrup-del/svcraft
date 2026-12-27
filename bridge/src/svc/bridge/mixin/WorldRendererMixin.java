package svc.bridge.mixin;
import com.llamalad7.mixinextras.injector.v2.WrapWithCondition; import com.mojang.blaze3d.buffers.GpuBufferSlice; import net.minecraft.*; import org.joml.*; import org.spongepowered.asm.mixin.Mixin; import org.spongepowered.asm.mixin.injection.*; import org.spongepowered.asm.mixin.injection.callback.*; import svc.bridge.Bridge;
@Mixin(value = class_761.class, priority = 500) public class WorldRendererMixin {
    private static final String LEVEL = "method_22710";
    @Inject(method = LEVEL, at = @At("HEAD")) private void svb$start(class_9922 a, class_9779 t, boolean o, class_4184 c, Matrix4f p, Matrix4f q, Matrix4f r, GpuBufferSlice f, Vector4f v, boolean s, CallbackInfo ci) { Bridge.levelStart(q); }
    @Inject(method = LEVEL, at = @At("RETURN")) private void svb$done(CallbackInfo ci) { Bridge.levelDone(); }
    // the ground, water and glass
    @WrapWithCondition(method = "method_62214", at = @At(value = "INVOKE", target = "Lnet/minecraft/class_11532;method_72170(Lnet/minecraft/class_11531;Lnet/minecraft/class_12137;)V")) private boolean svb$terrain(class_11532 s, class_11531 g, class_12137 p) { return !Bridge.skipWorld(); }
    @Inject(method = "method_62200", at = @At("HEAD"), cancellable = true) private void svb$sky(CallbackInfo ci) { if (Bridge.skipWorld()) ci.cancel(); }
    // see-through instead of the fog colour
    @ModifyVariable(method = "method_62218", at = @At("HEAD"), argsOnly = true) private Vector4f svb$clear(Vector4f v) { return Bridge.skipWorld() ? new Vector4f(0) : v; }
    // "improved transparency" draws into pictures of its own, which would lose the distances
    @Inject(method = "method_62907", at = @At("HEAD"), cancellable = true) private void svb$simple(CallbackInfoReturnable<class_279> r) { if (Bridge.skipWorld()) r.setReturnValue(null); }
}

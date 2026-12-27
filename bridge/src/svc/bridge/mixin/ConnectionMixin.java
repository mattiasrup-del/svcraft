package svc.bridge.mixin;
import io.netty.channel.ChannelHandlerContext; import net.minecraft.*; import org.spongepowered.asm.mixin.*; import org.spongepowered.asm.mixin.injection.*; import org.spongepowered.asm.mixin.injection.callback.CallbackInfo; import svc.bridge.Bridge;
@Mixin(class_2535.class) public class ConnectionMixin {
    @Shadow private volatile class_2547 field_11652;
    @Inject(method = "method_10770", at = @At("HEAD")) private void svb$tee(ChannelHandlerContext c, class_2596<?> p, CallbackInfo ci) { Bridge.packet(field_11652, p); }
}

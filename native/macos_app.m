#import <Cocoa/Cocoa.h>

/// Apply the embedded PNG app icon to NSApplication at runtime on macOS so that
/// both packaged `.app` bundles and direct `cargo run` / `target/*/Retty` launches
/// display the Retty icon in the Dock and Cmd+Tab switcher.
void retty_macos_set_app_icon(const uint8_t *png_bytes, size_t len) {
    if (!png_bytes || len == 0) {
        return;
    }
    @autoreleasepool {
        NSData *data = [NSData dataWithBytes:png_bytes length:len];
        if (!data) {
            return;
        }
        NSImage *img = [[NSImage alloc] initWithData:data];
        if (!img) {
            return;
        }
        [[NSApplication sharedApplication] setApplicationIconImage:img];
    }
}

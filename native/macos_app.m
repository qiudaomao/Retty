#import <Cocoa/Cocoa.h>
#import <objc/runtime.h>

static BOOL (*g_orig_should_handle_reopen)(id, SEL, NSApplication *, BOOL) = NULL;
static id g_did_become_active_observer = nil;
static BOOL g_activation_hooks_installed = NO;

static NSWindow *retty_primary_window(NSApplication *app) {
    NSWindow *key = [app keyWindow];
    if (key && ([key canBecomeMainWindow] || [key canBecomeKeyWindow])) {
        return key;
    }
    NSWindow *mainWin = [app mainWindow];
    if (mainWin && ([mainWin canBecomeMainWindow] || [mainWin canBecomeKeyWindow])) {
        return mainWin;
    }
    for (NSWindow *win in [app windows]) {
        if ([win canBecomeMainWindow] || [win canBecomeKeyWindow]) {
            return win;
        }
    }
    return nil;
}

static void retty_bring_window_to_front(NSApplication *app) {
    if (!app) {
        return;
    }
    if ([app isHidden]) {
        [app unhide:nil];
    }
    NSWindow *target = retty_primary_window(app);
    if (target) {
        if ([target isMiniaturized]) {
            [target deminiaturize:nil];
        }
        [target orderFrontRegardless];
        [target makeKeyAndOrderFront:nil];
    }
    if (@available(macOS 14.0, *)) {
        [app activate];
    }
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    [app activateIgnoringOtherApps:YES];
#pragma clang diagnostic pop
    if (target) {
        [target makeKeyAndOrderFront:nil];
    }
}

static BOOL retty_should_handle_reopen(id self, SEL _cmd, NSApplication *sender, BOOL flag) {
    BOOL res = YES;
    if (g_orig_should_handle_reopen) {
        res = g_orig_should_handle_reopen(self, _cmd, sender, flag);
    }
    NSApplication *app = sender ?: [NSApplication sharedApplication];
    retty_bring_window_to_front(app);
    dispatch_async(dispatch_get_main_queue(), ^{
        retty_bring_window_to_front(app);
    });
    return res;
}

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

/// Best-effort persistence of a custom icon on the running `.app` bundle via
/// `NSWorkspace.setIcon:forFile:options:` so a pinned Dock tile keeps the user's
/// chosen icon even after Retty quits. Passing `NULL` / `0` clears the custom
/// bundle icon back to the default `Retty.icns`.
void retty_macos_set_bundle_icon(const uint8_t *png_bytes, size_t len) {
    @autoreleasepool {
        NSBundle *bundle = [NSBundle mainBundle];
        NSString *bundlePath = [bundle bundlePath];
        if (!bundlePath || ![bundlePath hasSuffix:@".app"]) {
            return;
        }
        if (![[NSFileManager defaultManager] isWritableFileAtPath:bundlePath]) {
            return;
        }
        NSImage *img = nil;
        if (png_bytes && len > 0) {
            NSData *data = [NSData dataWithBytes:png_bytes length:len];
            if (data) {
                img = [[NSImage alloc] initWithData:data];
            }
            if (!img) {
                return;
            }
        }
        [[NSWorkspace sharedWorkspace] setIcon:img forFile:bundlePath options:0];
    }
}

/// Ensure clicking the Retty Dock icon (or reactivating Retty via Cmd+Tab / Spotlight / `open -a`)
/// always unhides, deminiaturizes, raises, and focuses the Retty window on macOS — even when
/// Retty was unfocused behind another app, minimized, or launched as an unbundled binary.
void retty_macos_install_activation_hooks(void) {
    if (g_activation_hooks_installed) {
        return;
    }
    g_activation_hooks_installed = YES;

    @autoreleasepool {
        NSApplication *app = [NSApplication sharedApplication];
        id delegate = [app delegate];
        if (delegate) {
            Class cls = [delegate class];
            SEL sel = @selector(applicationShouldHandleReopen:hasVisibleWindows:);
            Method m = class_getInstanceMethod(cls, sel);
            if (m) {
                g_orig_should_handle_reopen =
                    (BOOL (*)(id, SEL, NSApplication *, BOOL))method_getImplementation(m);
                method_setImplementation(m, (IMP)retty_should_handle_reopen);
            } else {
                class_addMethod(cls, sel, (IMP)retty_should_handle_reopen, "c@:@c");
            }
        }

        g_did_become_active_observer = [[NSNotificationCenter defaultCenter]
            addObserverForName:NSApplicationDidBecomeActiveNotification
                        object:app
                         queue:[NSOperationQueue mainQueue]
                    usingBlock:^(__unused NSNotification *note) {
                        NSWindow *target = retty_primary_window(app);
                        if (target && ([target isMiniaturized] || ![target isKeyWindow] || ![target isVisible])) {
                            retty_bring_window_to_front(app);
                        }
                    }];
    }
}

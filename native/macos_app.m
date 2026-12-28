#import <Cocoa/Cocoa.h>
#import <dlfcn.h>
#import <objc/runtime.h>

static BOOL (*g_orig_should_handle_reopen)(id, SEL, NSApplication *, BOOL) = NULL;
static id g_did_become_active_observer = nil;
static BOOL g_activation_hooks_installed = NO;

static BOOL retty_is_gpui_app_window(NSWindow *win) {
    if (!win) {
        return NO;
    }
    Class gpuiWindowClass = NSClassFromString(@"GPUIWindow");
    if (gpuiWindowClass) {
        return [win isKindOfClass:gpuiWindowClass];
    }
    // Defensive fallback if GPUI ever renames its window subclass:
    // skip AppKit system overlays (e.g. TUINSWindow / cursor input-source indicator,
    // tooltips, IME candidate panels, popovers) by requiring normal-level main windows.
    return ![win isKindOfClass:[NSPanel class]]
        && [win level] == NSNormalWindowLevel
        && [win canBecomeMainWindow];
}

static NSWindow *retty_primary_window(NSApplication *app) {
    NSWindow *key = [app keyWindow];
    if (retty_is_gpui_app_window(key) && ([key canBecomeMainWindow] || [key canBecomeKeyWindow])) {
        return key;
    }
    NSWindow *mainWin = [app mainWindow];
    if (retty_is_gpui_app_window(mainWin) && ([mainWin canBecomeMainWindow] || [mainWin canBecomeKeyWindow])) {
        return mainWin;
    }
    for (NSWindow *win in [app windows]) {
        if (retty_is_gpui_app_window(win) && ([win canBecomeMainWindow] || [win canBecomeKeyWindow])) {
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

/// Read an image directly from macOS `NSPasteboard.generalPasteboard` as PNG bytes.
///
/// `gpui_platform_macos::Pasteboard::read()` returns early with only `ClipboardEntry::String`
/// whenever `public.utf8-plain-text` is present alongside an image (which Chrome, Safari,
/// Preview, WeChat, Telegram, Snipaste, CleanShot, etc. routinely put on the pasteboard).
/// Calling this directly ensures pasting copied screenshots or browser images always works.
///
/// Returns `1` on success (caller must free `*out_bytes` via `retty_macos_free_bytes`), or `0`
/// if no intentional image is on the clipboard.
int retty_macos_read_clipboard_image_png(uint8_t **out_bytes, size_t *out_len) {
    if (!out_bytes || !out_len) {
        return 0;
    }
    *out_bytes = NULL;
    *out_len = 0;

    @autoreleasepool {
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        if (!pb) {
            return 0;
        }
        NSArray<NSPasteboardType> *types = [pb types];
        if (!types || [types count] == 0) {
            return 0;
        }

        // Skip if Finder copied file URLs — let ExternalPaths handle those with real filenames.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        if ([types containsObject:NSFilenamesPboardType]) {
            id filenames = [pb propertyListForType:NSFilenamesPboardType];
            if ([filenames isKindOfClass:[NSArray class]] && [(NSArray *)filenames count] > 0) {
                return 0;
            }
        }
#pragma clang diagnostic pop

        NSData *pngData = nil;
        if ([types containsObject:NSPasteboardTypePNG]) {
            pngData = [pb dataForType:NSPasteboardTypePNG];
        }
        if (!pngData || [pngData length] == 0) {
            NSPasteboardType jpegType = @"public.jpeg";
            if ([types containsObject:jpegType]) {
                NSData *raw = [pb dataForType:jpegType];
                if (raw && [raw length] > 0) {
                    NSBitmapImageRep *rep = [NSBitmapImageRep imageRepWithData:raw];
                    if (rep) {
                        pngData = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
                    }
                }
            }
        }
        if ((!pngData || [pngData length] == 0) && [types containsObject:NSPasteboardTypeTIFF]) {
            // Only accept TIFF when there is no rich multi-word plain text (avoids hijacking
            // spreadsheet/Keynote text copies that also attach a preview TIFF).
            BOOL allowTiff = YES;
            if ([types containsObject:NSPasteboardTypeString]) {
                NSString *txt = [pb stringForType:NSPasteboardTypeString];
                if (txt) {
                    NSString *trimmed = [txt stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]];
                    if ([trimmed length] > 0) {
                        NSString *lower = [trimmed lowercaseString];
                        BOOL looksLikeUrlOrFile =
                            [lower hasPrefix:@"http://"] ||
                            [lower hasPrefix:@"https://"] ||
                            [lower hasSuffix:@".png"] ||
                            [lower hasSuffix:@".jpg"] ||
                            [lower hasSuffix:@".jpeg"] ||
                            [lower hasSuffix:@".webp"] ||
                            [lower hasSuffix:@".gif"] ||
                            [lower hasSuffix:@".heic"] ||
                            [lower hasSuffix:@".tiff"];
                        if (!looksLikeUrlOrFile) {
                            allowTiff = NO;
                        }
                    }
                }
            }
            if (allowTiff) {
                NSData *tiff = [pb dataForType:NSPasteboardTypeTIFF];
                if (tiff && [tiff length] > 0) {
                    NSBitmapImageRep *rep = [NSBitmapImageRep imageRepWithData:tiff];
                    if (rep) {
                        pngData = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
                    }
                }
            }
        }

        if (!pngData || [pngData length] == 0) {
            return 0;
        }
        size_t len = (size_t)[pngData length];
        uint8_t *buf = (uint8_t *)malloc(len);
        if (!buf) {
            return 0;
        }
        memcpy(buf, [pngData bytes], len);
        *out_bytes = buf;
        *out_len = len;
        return 1;
    }
}

void retty_macos_free_bytes(uint8_t *ptr) {
    if (ptr) {
        free(ptr);
    }
}

typedef uint32_t RettyCGSConnectionID;
typedef RettyCGSConnectionID (*RettyCGSMainConnectionIDFn)(void);
typedef int32_t (*RettyCGSSetWindowBackgroundBlurRadiusFn)(RettyCGSConnectionID cid, NSInteger wid, int radius);

static int32_t g_retty_target_blur_radius = -1;

static int retty_macos_apply_cgs_blur_now(int32_t radius) {
    static RettyCGSMainConnectionIDFn fn_main_conn = NULL;
    static RettyCGSSetWindowBackgroundBlurRadiusFn fn_set_blur = NULL;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        fn_main_conn = (RettyCGSMainConnectionIDFn)dlsym(RTLD_DEFAULT, "CGSMainConnectionID");
        fn_set_blur = (RettyCGSSetWindowBackgroundBlurRadiusFn)dlsym(
            RTLD_DEFAULT, "CGSSetWindowBackgroundBlurRadius"
        );
    });
    if (!fn_main_conn || !fn_set_blur) {
        return 0;
    }
    RettyCGSConnectionID cid = fn_main_conn();
    if (cid == 0) {
        return 0;
    }
    int clamped = radius < 0 ? 0 : (radius > 80 ? 80 : radius);
    int applied = 0;
    @autoreleasepool {
        NSApplication *app = [NSApplication sharedApplication];
        for (NSWindow *win in [app windows]) {
            // Only blur Retty's own GPUI main windows. Calling CGSSetWindowBackgroundBlurRadius
            // on AppKit's private in-process overlay windows (such as macOS's floating input-source
            // / Caps Lock indicator pill, tooltips, or IME panels) blurs their entire transparent
            // square backing window over the terminal content.
            if (!retty_is_gpui_app_window(win)) {
                continue;
            }
            NSInteger wid = [win windowNumber];
            if (wid > 0) {
                fn_set_blur(cid, wid, clamped);
                applied = 1;
            }
        }
    }
    return applied;
}

/// Returns `1` when macOS WindowServer supports per-window Gaussian blur radius adjustment.
int retty_macos_supports_blur_radius(void) {
    static int supported = 0;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        void *c = dlsym(RTLD_DEFAULT, "CGSMainConnectionID");
        void *b = dlsym(RTLD_DEFAULT, "CGSSetWindowBackgroundBlurRadius");
        supported = (c != NULL && b != NULL) ? 1 : 0;
    });
    return supported;
}

/// Apply an exact Gaussian blur radius (`0..=80` px) to all Retty NSWindows via SkyLight / CGS.
void retty_macos_set_window_blur_radius(int32_t radius) {
    g_retty_target_blur_radius = radius;
    retty_macos_apply_cgs_blur_now(radius);
    dispatch_async(dispatch_get_main_queue(), ^{
        if (g_retty_target_blur_radius == radius) {
            retty_macos_apply_cgs_blur_now(radius);
        }
    });
}

typedef void (*RettyTextMenuCallback)(int32_t action_id, void *user_data);

@interface RettyTextMenuTarget : NSObject
@property (nonatomic, assign) int32_t chosenAction;
- (void)handleMenuItem:(NSMenuItem *)sender;
@end

@implementation RettyTextMenuTarget
- (void)handleMenuItem:(NSMenuItem *)sender {
    self.chosenAction = (int32_t)sender.tag;
}
@end

/// Pop up a genuine native macOS `NSMenu` for editable text inputs or read-only Chat text
/// on the next main-queue turn (avoiding any GPUI RefCell re-entrancy during mouse events).
///
/// Flags:
/// - bit 0 (1):  editable (shows Cut / Copy / Paste / Select All; otherwise Copy / Copy Paragraph / Select All)
/// - bit 1 (2):  has_selection
/// - bit 2 (4):  can_paste
/// - bit 3 (8):  has_text
/// - bit 4 (16): is_zh (Simplified Chinese labels)
///
/// Callback action IDs:
/// - 0: cancelled
/// - 1: Cut
/// - 2: Copy
/// - 3: Paste
/// - 4: Select All
/// - 5: Copy Paragraph / Block
void retty_macos_popup_text_menu(
    uint32_t flags,
    RettyTextMenuCallback callback,
    void *user_data
) {
    if (!callback) {
        return;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        @autoreleasepool {
            BOOL editable = (flags & 1u) != 0;
            BOOL hasSelection = (flags & 2u) != 0;
            BOOL canPaste = (flags & 4u) != 0;
            BOOL hasText = (flags & 8u) != 0;
            BOOL isZh = (flags & 16u) != 0;

            RettyTextMenuTarget *target = [[RettyTextMenuTarget alloc] init];
            target.chosenAction = 0;

            NSMenu *menu = [[NSMenu alloc] initWithTitle:@""];
            [menu setAutoenablesItems:NO];

            NSMenuItem * (^makeItem)(NSString *, NSString *, NSInteger, BOOL) =
                ^NSMenuItem *(NSString *title, NSString *keyEq, NSInteger tag, BOOL enabled) {
                    NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:title
                                                                  action:@selector(handleMenuItem:)
                                                           keyEquivalent:keyEq];
                    [item setTarget:target];
                    [item setTag:tag];
                    [item setEnabled:enabled];
                    if ([keyEq length] > 0) {
                        [item setKeyEquivalentModifierMask:NSEventModifierFlagCommand];
                    }
                    return item;
                };

            if (editable) {
                [menu addItem:makeItem(isZh ? @"剪切" : @"Cut", @"x", 1, hasSelection)];
                [menu addItem:makeItem(isZh ? @"拷贝" : @"Copy", @"c", 2, hasSelection)];
                [menu addItem:makeItem(isZh ? @"粘贴" : @"Paste", @"v", 3, canPaste)];
                [menu addItem:[NSMenuItem separatorItem]];
                [menu addItem:makeItem(isZh ? @"全选" : @"Select All", @"a", 4, hasText)];
            } else {
                [menu addItem:makeItem(isZh ? @"拷贝" : @"Copy", @"c", 2, hasSelection)];
                [menu addItem:makeItem(isZh ? @"复制整段" : @"Copy Block", @"", 5, hasText)];
                [menu addItem:[NSMenuItem separatorItem]];
                [menu addItem:makeItem(isZh ? @"全选" : @"Select All", @"a", 4, hasText)];
            }

            NSPoint loc = [NSEvent mouseLocation];
            [menu popUpMenuPositioningItem:nil atLocation:loc inView:nil];

            callback(target.chosenAction, user_data);
        }
    });
}

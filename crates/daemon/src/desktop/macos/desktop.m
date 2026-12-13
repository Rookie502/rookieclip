#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <Carbon/Carbon.h>
#import <ServiceManagement/ServiceManagement.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <errno.h>
#include <stdio.h>
#include "paste_ipc.h"
#import <Security/Security.h>
#import <QuartzCore/QuartzCore.h>
#import "resident.h"

enum { RcRegister = 1, RcMenu, RcLogin, RcApproval, RcReady, RcSwitch, RcCancel, RcStop };
static int32_t send_host(int32_t operation, uint32_t a, uint32_t b);
static NSString *control_name(void);
static void worker_terminating(void);
static BOOL start_port(NSString *name, CFMessagePortCallBack callback, void *context);
static CFDataRef receive_event(CFMessagePortRef port, SInt32 event, CFDataRef data, void *context);
static CFMessagePortRef bridge;

typedef void (*DesktopEvent)(void *, uint32_t);
typedef void (*ConfirmationResult)(void *, bool);

enum {
    RcHotkey, RcTrayOpen, RcSettings, RcStartup, RcQuit, RcQuickSize, RcExit, RcReopen,
    RcAppearanceChanged, RcPrivate, RcQuickDismiss,
};

static char appearance_context;
static __weak NSWindow *managerWindow;
static id closeMonitor;
static NSUInteger activationRequest;

// Use the public selectors through a protocol so older build SDKs also support
// the glass titlebar when the app runs on a system with NSGlassEffectView.
@protocol RCGlassEffect
@property (nonatomic, strong) NSView *contentView;
@property (nonatomic) CGFloat cornerRadius;
@end

@interface RCDesktopShell : NSObject
@property (nonatomic) DesktopEvent event;
@property (nonatomic) void *context;
@property (nonatomic, strong) NSStatusItem *item;
@property (nonatomic, strong) NSMenu *menu;
@property (nonatomic, strong) NSMenuItem *startup;
@property (nonatomic, strong) NSMenuItem *privacy;
@property (nonatomic) EventHandlerRef eventHandler;
@property (nonatomic) EventHotKeyRef hotkey;
@property (nonatomic) BOOL hotkeyPressed;
@property (nonatomic) BOOL hosted;
@property (nonatomic) uint32_t menuState;
- (void)emit:(uint32_t)event;
@end

@implementation RCDesktopShell
- (void)emit:(uint32_t)event {
    self.event(self.context, event);
}

- (void)click:(NSStatusBarButton *)button {
    NSEvent *event = NSApp.currentEvent;
    if (event.type == NSEventTypeRightMouseUp || (event.modifierFlags & NSEventModifierFlagControl)) {
        if (@available(macOS 11.0, *)) {
            self.menu.appearance = button.effectiveAppearance;
        }
        [self.menu popUpMenuPositioningItem:nil atLocation:NSZeroPoint inView:button];
    } else {
        [self emit:RcTrayOpen];
    }
}

- (void)command:(NSMenuItem *)item {
    uint32_t command = (uint32_t)item.tag;
    // Let AppKit finish dismissing the status menu before handing off focus.
    if (command == RcSettings) {
        dispatch_async(dispatch_get_main_queue(), ^{ [self emit:command]; });
    } else {
        [self emit:command];
    }
}

- (void)resized:(NSNotification *)notice {
    [self emit:RcQuickSize];
}

- (void)terminating:(NSNotification *)notice {
    // AppKit need not run another Slint tick before it exits.
    if (self.hosted) worker_terminating();
    [self emit:RcExit];
}

- (void)displayOptionsChanged:(NSNotification *)notice {
    [self emit:RcAppearanceChanged];
}

- (void)reopen:(NSAppleEventDescriptor *)event reply:(NSAppleEventDescriptor *)reply {
    // Launch Services activation must not route back through the normal
    // Dock action (which could select a different visible window).
    if (![event paramDescriptorForKeyword:'RcFo']) [self emit:RcReopen];
}

- (void)observeValueForKeyPath:(NSString *)keyPath ofObject:(id)object
                       change:(NSDictionary<NSKeyValueChangeKey, id> *)change
                      context:(void *)context {
    if (context == &appearance_context) {
        [self emit:RcAppearanceChanged];
    } else {
        [super observeValueForKeyPath:keyPath ofObject:object change:change context:context];
    }
}
@end

@interface RCGlassTitlebarController : NSTitlebarAccessoryViewController
@property (nonatomic, weak) RCDesktopShell *shell;
@end

@implementation RCGlassTitlebarController
- (void)command:(NSButton *)button {
    [self.shell emit:(uint32_t)button.tag];
}
@end

static OSStatus hotkey_event(EventHandlerCallRef __unused next, EventRef event, void *context) {
    EventHotKeyID identity;
    OSStatus result = GetEventParameter(event, kEventParamDirectObject, typeEventHotKeyID,
                                        NULL, sizeof(identity), NULL, &identity);
    if (result != noErr || identity.signature != 'RClp' || identity.id != 1) {
        return eventNotHandledErr;
    }
    RCDesktopShell *shell = (__bridge RCDesktopShell *)context;
    if (GetEventKind(event) == kEventHotKeyReleased) {
        shell.hotkeyPressed = NO;
    } else if (!shell.hotkeyPressed) {
        shell.hotkeyPressed = YES;
        [shell emit:RcHotkey];
    }
    return noErr;
}

void rc_desktop_prepare(void) {
    [NSApplication.sharedApplication setActivationPolicy:NSApplicationActivationPolicyAccessory];
}

void rc_desktop_set_appearance(uint32_t mode) {
    NSString *name = mode == 1 ? NSAppearanceNameAqua :
                     mode == 2 ? NSAppearanceNameDarkAqua : nil;
    if (name) {
        if (![NSApp.appearance.name isEqualToString:name]) {
            NSApp.appearance = [NSAppearance appearanceNamed:name];
        }
    } else if (NSApp.appearance) {
        NSApp.appearance = nil;
    }
}

bool rc_desktop_effective_dark(void) {
    @autoreleasepool {
        return [[NSApp.effectiveAppearance bestMatchFromAppearancesWithNames:
                 @[NSAppearanceNameAqua, NSAppearanceNameDarkAqua]]
                isEqualToString:NSAppearanceNameDarkAqua];
    }
}

bool rc_desktop_reduce_motion(void) {
    return NSWorkspace.sharedWorkspace.accessibilityDisplayShouldReduceMotion;
}

bool rc_desktop_confirm(void *opaque, const char *title, const char *detail,
                        const char *confirmTitle, ConfirmationResult result, void *context) {
    NSView *view = (__bridge NSView *)opaque;
    NSWindow *window = view.window;
    if (!window.isVisible || window.attachedSheet) {
        return false;
    }

    NSAlert *alert = [NSAlert new];
    alert.alertStyle = NSAlertStyleWarning;
    alert.messageText = [NSString stringWithUTF8String:title];
    alert.informativeText = [NSString stringWithUTF8String:detail];
    NSButton *cancel = [alert addButtonWithTitle:@"取消"];
    NSButton *confirm = [alert addButtonWithTitle:[NSString stringWithUTF8String:confirmTitle]];
    confirm.keyEquivalent = @"";
    cancel.keyEquivalent = @"\033";
    alert.window.defaultButtonCell = (NSButtonCell *)cancel.cell;
    if (@available(macOS 11.0, *)) {
        confirm.hasDestructiveAction = YES;
    }
    [alert beginSheetModalForWindow:window completionHandler:^(NSModalResponse response) {
        result(context, response == NSAlertSecondButtonReturn);
    }];
    return true;
}

bool rc_desktop_open_location(const char *target, bool isURL) {
    @autoreleasepool {
        NSString *location = [NSString stringWithUTF8String:target];
        if (!location) {
            return false;
        }
        NSURL *url = isURL ? [NSURL URLWithString:location] : [NSURL fileURLWithPath:location];
        return url && [NSWorkspace.sharedWorkspace openURL:url];
    }
}

static void update_status_button(NSStatusBarButton *button, bool privateMode) {
    NSString *label = privateMode ? @"RookieClip · 隐身模式" : @"RookieClip";
    NSImage *image = nil;
    if (@available(macOS 11.0, *)) {
        image = [[NSImage imageWithSystemSymbolName:(privateMode ? @"eye.slash" : @"list.clipboard")
                            accessibilityDescription:label] copy];
        image.template = YES;
    }
    button.image = image;
    button.title = image ? @"" : privateMode ? @"RC 隐" : @"RC";
    button.toolTip = label;
}

void *rc_desktop_create(DesktopEvent event, void *context) {
    RCDesktopShell *shell = [RCDesktopShell new];
    shell.event = event;
    shell.context = context;
    if (rc_is_worker() && control_name().length) {
        NSString *name = [NSString stringWithFormat:@"%@.%d", control_name(), getpid()];
        shell.hosted = start_port(name, receive_event, (__bridge void *)shell);
    }
    if (!shell.hosted) {
        shell.item = [NSStatusBar.systemStatusBar statusItemWithLength:NSVariableStatusItemLength];
        NSStatusBarButton *button = shell.item.button;
        update_status_button(button, false);
        button.target = shell;
        button.action = @selector(click:);
        [button sendActionOn:NSEventMaskLeftMouseUp | NSEventMaskRightMouseUp];

        shell.menu = [NSMenu new];
        shell.menu.autoenablesItems = NO;
        NSArray<NSString *> *titles = @[@"设置", @"登录时启动", @"隐身模式", @"退出"];
        const NSInteger tags[] = {RcSettings, RcStartup, RcPrivate, RcQuit};
        for (NSUInteger index = 0; index < titles.count; index++) {
            NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:titles[index]
                                                    action:@selector(command:) keyEquivalent:@""];
            item.target = shell;
            item.tag = tags[index];
            [shell.menu addItem:item];
            if (item.tag == RcStartup) {
                shell.startup = item;
            } else if (item.tag == RcPrivate) {
                shell.privacy = item;
            }
        }

        EventTypeSpec keys[] = {
            {kEventClassKeyboard, kEventHotKeyPressed},
            {kEventClassKeyboard, kEventHotKeyReleased},
        };
        EventHandlerRef handler = NULL;
        if (InstallEventHandler(GetApplicationEventTarget(), hotkey_event, 2, keys,
                                (__bridge void *)shell, &handler) == noErr) {
            shell.eventHandler = handler;
        }
    }
    [NSNotificationCenter.defaultCenter addObserver:shell selector:@selector(terminating:)
        name:NSApplicationWillTerminateNotification object:NSApp];
    NSWorkspace *workspace = NSWorkspace.sharedWorkspace;
    [workspace.notificationCenter addObserver:shell selector:@selector(displayOptionsChanged:)
        name:NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification object:workspace];
    [NSApp addObserver:shell forKeyPath:@"effectiveAppearance" options:0 context:&appearance_context];
    [NSAppleEventManager.sharedAppleEventManager setEventHandler:shell
        andSelector:@selector(reopen:reply:)
        forEventClass:kCoreEventClass andEventID:kAEReopenApplication];
    return (__bridge_retained void *)shell;
}

bool rc_desktop_hosts_paste(void) {
    return [NSBundle.mainBundle objectForInfoDictionaryKey:@"RookieClipPasteHost"] != nil;
}

bool rc_desktop_paste_socket(char *path, size_t capacity) {
    @autoreleasepool {
        const char *value = rc_paste_socket_path(NSBundle.mainBundle).fileSystemRepresentation;
        return value && strlcpy(path, value, capacity) < capacity;
    }
}

static NSURL *paste_host_url(NSBundle *client) {
    NSFileManager *files = NSFileManager.defaultManager;
    NSURL *legacy = rc_sibling_app(client, @"RookieClipPasteHost");
    if (!legacy || [files fileExistsAtPath:legacy.path]) return legacy;

    // The copy in Application Support keeps the same ad-hoc identity across
    // Sparkle updates. Never replace an existing, authorized helper.
    NSURL *source = [[client.bundleURL URLByAppendingPathComponent:@"Contents/Helpers"]
        URLByAppendingPathComponent:legacy.lastPathComponent];
    NSURL *support = [files URLsForDirectory:NSApplicationSupportDirectory
                                  inDomains:NSUserDomainMask].firstObject;
    NSString *name = [client objectForInfoDictionaryKey:@"CFBundleName"];
    if (!support || !name.length || ![name isEqualToString:name.lastPathComponent]) return nil;
    NSURL *parent = [[support URLByAppendingPathComponent:name] URLByAppendingPathComponent:@"Helpers"];
    NSURL *destination = [parent URLByAppendingPathComponent:legacy.lastPathComponent];
    if ([files fileExistsAtPath:destination.path]) return destination;
    NSDictionary *permissions = @{NSFilePosixPermissions: @(0700)};
    if (![files createDirectoryAtURL:parent withIntermediateDirectories:YES
                           attributes:permissions error:NULL]) return nil;
    NSURL *stage = [parent URLByAppendingPathComponent:
        [@".paste-" stringByAppendingString:NSUUID.UUID.UUIDString]];
    if (![files createDirectoryAtURL:stage withIntermediateDirectories:NO
                           attributes:permissions error:NULL]) return nil;
    NSURL *copy = [stage URLByAppendingPathComponent:legacy.lastPathComponent];
    BOOL installed = [files copyItemAtURL:source toURL:copy error:NULL] &&
        (renamex_np(copy.fileSystemRepresentation, destination.fileSystemRepresentation, RENAME_EXCL) == 0 ||
         errno == EEXIST);
    [files removeItemAtURL:stage error:NULL];
    return installed ? destination : nil;
}

static NSRunningApplication *pasteProcess;
static BOOL launchingPaste;
static NSTimeInterval pasteAttempt;

void rc_desktop_start_paste_host(void) {
    if (!rc_desktop_hosts_paste() || launchingPaste || (pasteProcess && !pasteProcess.isTerminated)) return;
    NSTimeInterval now = NSProcessInfo.processInfo.systemUptime;
    if (pasteAttempt && now - pasteAttempt < 2) return;
    pasteAttempt = now;
    const char *isolated = getenv("ROOKIECLIP_DB_PATH");
    if (isolated && *isolated) return;
    NSBundle *client = NSBundle.mainBundle;
    NSURL *url = paste_host_url(client);
    NSBundle *host = url ? [NSBundle bundleWithURL:url] : nil;
    NSString *identifier = host.bundleIdentifier;
    if (!identifier || ![[host objectForInfoDictionaryKey:@"RookieClipDesktopBundleID"]
            isEqualToString:client.bundleIdentifier] ||
        ![[host objectForInfoDictionaryKey:@"RookieClipPasteSocket"]
            isEqualToString:[client objectForInfoDictionaryKey:@"RookieClipPasteSocket"]]) {
        NSLog(@"RookieClip could not locate its paste helper");
        return;
    }
    for (NSRunningApplication *process in [NSRunningApplication runningApplicationsWithBundleIdentifier:identifier]) {
        if ([process.bundleURL.URLByResolvingSymlinksInPath.path
                isEqualToString:url.URLByResolvingSymlinksInPath.path]) {
            pasteProcess = process;
            return;
        }
    }
    launchingPaste = YES;
    NSWorkspaceOpenConfiguration *options = [NSWorkspaceOpenConfiguration configuration];
    options.activates = NO;
    options.arguments = @[@"--paste-only", @"--desktop-pid", @(getpid()).stringValue];
    [NSWorkspace.sharedWorkspace openApplicationAtURL:url configuration:options
        completionHandler:^(NSRunningApplication *app, NSError *error) {
            dispatch_async(dispatch_get_main_queue(), ^{
                launchingPaste = NO;
                pasteProcess = app;
                if (error) NSLog(@"RookieClip paste host: %@", error);
            });
        }];
}

void rc_desktop_clear_hotkey(void *opaque) {
    RCDesktopShell *shell = (__bridge RCDesktopShell *)opaque;
    if (shell.hotkey) {
        UnregisterEventHotKey(shell.hotkey);
        shell.hotkey = NULL;
    }
    shell.hotkeyPressed = NO;
}

void rc_desktop_destroy(void *opaque) {
    RCDesktopShell *shell = CFBridgingRelease(opaque);
    ++activationRequest;
    if (closeMonitor) {
        [NSEvent removeMonitor:closeMonitor];
        closeMonitor = nil;
    }
    if (shell.hosted && bridge) {
        CFMessagePortInvalidate(bridge);
        CFRelease(bridge);
        bridge = NULL;
    }
    rc_desktop_clear_hotkey((__bridge void *)shell);
    if (shell.eventHandler) {
        RemoveEventHandler(shell.eventHandler);
    }
    [NSAppleEventManager.sharedAppleEventManager
        removeEventHandlerForEventClass:kCoreEventClass andEventID:kAEReopenApplication];
    [NSApp removeObserver:shell forKeyPath:@"effectiveAppearance" context:&appearance_context];
    [NSNotificationCenter.defaultCenter removeObserver:shell];
    [NSWorkspace.sharedWorkspace.notificationCenter removeObserver:shell];
    if (shell.item) {
        [NSStatusBar.systemStatusBar removeStatusItem:shell.item];
    }
}

bool rc_desktop_has_menu_bar_item(void *opaque) {
    RCDesktopShell *shell = (__bridge RCDesktopShell *)opaque;
    return shell.hosted || shell.item != nil;
}

void rc_desktop_update_tray_menu(void *opaque, bool enabled, bool startupReady, bool privateReady) {
    RCDesktopShell *shell = (__bridge RCDesktopShell *)opaque;
    if (shell.hosted) {
        uint32_t state = (shell.menuState & 8) | enabled | (startupReady << 1) | (privateReady << 2);
        if (state != shell.menuState && send_host(RcMenu, state, 0) == 0) shell.menuState = state;
        return;
    }
    shell.startup.state = enabled ? NSControlStateValueOn : NSControlStateValueOff;
    shell.startup.enabled = startupReady;
    shell.privacy.enabled = privateReady;
}

void rc_desktop_set_private_mode(void *opaque, bool enabled) {
    RCDesktopShell *shell = (__bridge RCDesktopShell *)opaque;
    update_status_button(shell.item.button, enabled);
    if (shell.hosted) {
        shell.menuState = (shell.menuState & 7) | (enabled << 3);
        send_host(RcMenu, shell.menuState, 0);
        return;
    }
    shell.privacy.state = enabled ? NSControlStateValueOn : NSControlStateValueOff;
}

// Use the same letter, number and function-key syntax as the Windows settings.
static int hotkey_code(uint32_t key) {
    static const UInt32 letters[] = {
        kVK_ANSI_A, kVK_ANSI_B, kVK_ANSI_C, kVK_ANSI_D, kVK_ANSI_E, kVK_ANSI_F,
        kVK_ANSI_G, kVK_ANSI_H, kVK_ANSI_I, kVK_ANSI_J, kVK_ANSI_K, kVK_ANSI_L,
        kVK_ANSI_M, kVK_ANSI_N, kVK_ANSI_O, kVK_ANSI_P, kVK_ANSI_Q, kVK_ANSI_R,
        kVK_ANSI_S, kVK_ANSI_T, kVK_ANSI_U, kVK_ANSI_V, kVK_ANSI_W, kVK_ANSI_X,
        kVK_ANSI_Y, kVK_ANSI_Z,
    };
    static const UInt32 digits[] = {
        kVK_ANSI_0, kVK_ANSI_1, kVK_ANSI_2, kVK_ANSI_3, kVK_ANSI_4,
        kVK_ANSI_5, kVK_ANSI_6, kVK_ANSI_7, kVK_ANSI_8, kVK_ANSI_9,
    };
    static const UInt32 functions[] = {
        kVK_F1, kVK_F2, kVK_F3, kVK_F4, kVK_F5, kVK_F6,
        kVK_F7, kVK_F8, kVK_F9, kVK_F10, kVK_F11,
    };
    if (key >= 'A' && key <= 'Z') {
        return letters[key - 'A'];
    }
    if (key >= '0' && key <= '9') {
        return digits[key - '0'];
    }
    if (key >= 0x70 && key <= 0x7a) {
        return functions[key - 0x70];
    }
    return -1;
}

bool rc_desktop_register_hotkey(void *opaque, uint32_t modifiers, uint32_t key) {
    RCDesktopShell *shell = (__bridge RCDesktopShell *)opaque;
    if (shell.hosted) return send_host(RcRegister, modifiers, key) == 1;
    int code = hotkey_code(key);
    if (!shell.eventHandler || code < 0) {
        return false;
    }
    UInt32 flags = (modifiers & 1 ? optionKey : 0) |
                   (modifiers & 2 ? controlKey : 0) |
                   (modifiers & 4 ? shiftKey : 0) |
                   (modifiers & 8 ? cmdKey : 0);
    EventHotKeyID identity = {'RClp', 1};
    EventHotKeyRef hotkey = NULL;
    if (RegisterEventHotKey((UInt32)code, flags, identity, GetApplicationEventTarget(),
                            0, &hotkey) != noErr) {
        return false;
    }
    shell.hotkey = hotkey;
    return true;
}

static NSWindow *window_for(void *view) {
    return ((__bridge NSView *)view).window;
}

static bool configure_glass_titlebar(NSWindow *window, RCDesktopShell *quickShell);

int32_t rc_desktop_watch_quick_size(void *opaque, void *view) {
    NSWindow *window = window_for(view);
    if (!window) {
        return -1;
    }
    RCDesktopShell *shell = (__bridge RCDesktopShell *)opaque;
    window.collectionBehavior = (window.collectionBehavior & ~NSWindowCollectionBehaviorCanJoinAllSpaces)
        | NSWindowCollectionBehaviorMoveToActiveSpace;
    window.styleMask |= NSWindowStyleMaskTitled | NSWindowStyleMaskResizable;
    bool glass = configure_glass_titlebar(window, shell);
    if (glass) {
        // Reserve a native titlebar so the glass does not cover the search field.
        window.styleMask &= ~NSWindowStyleMaskFullSizeContentView;
    } else {
        window.styleMask |= NSWindowStyleMaskFullSizeContentView;
    }
    window.titleVisibility = NSWindowTitleHidden;
    window.titlebarAppearsTransparent = !glass;
    if (@available(macOS 11.0, *)) {
        window.titlebarSeparatorStyle = NSTitlebarSeparatorStyleNone;
    }
    [window standardWindowButton:NSWindowCloseButton].hidden = YES;
    [window standardWindowButton:NSWindowMiniaturizeButton].hidden = YES;
    [window standardWindowButton:NSWindowZoomButton].hidden = YES;
    window.hasShadow = YES;
    [NSNotificationCenter.defaultCenter removeObserver:shell
        name:NSWindowDidEndLiveResizeNotification object:nil];
    [NSNotificationCenter.defaultCenter addObserver:shell selector:@selector(resized:)
        name:NSWindowDidEndLiveResizeNotification object:window];
    return glass ? 1 : 0;
}

uintptr_t rc_desktop_window_id(void *view) {
    return (uintptr_t)(__bridge void *)window_for(view);
}

static bool configure_glass_titlebar(NSWindow *window, RCDesktopShell *quickShell) {
    Class glassClass = NSClassFromString(@"NSGlassEffectView");
    if (!glassClass || !(window.styleMask & NSWindowStyleMaskTitled) || !window.title.length) {
        return false;
    }
    for (NSTitlebarAccessoryViewController *accessory in window.titlebarAccessoryViewControllers) {
        if ([accessory isKindOfClass:RCGlassTitlebarController.class]) {
            return true;
        }
    }

    RCGlassTitlebarController *controller = [RCGlassTitlebarController new];
    controller.shell = quickShell;
    NSArray<NSControl *> *controls;
    if (quickShell) {
        NSButton *settings = [NSButton buttonWithTitle:@"设置" target:controller action:@selector(command:)];
        NSButton *close = [NSButton buttonWithTitle:@"关闭" target:controller action:@selector(command:)];
        settings.tag = RcSettings;
        close.tag = RcQuickDismiss;
        settings.bordered = NO;
        close.bordered = NO;
        controls = @[settings, close];
    } else {
        NSTextField *title = [NSTextField labelWithString:window.title];
        title.font = [NSFont systemFontOfSize:NSFont.systemFontSize weight:NSFontWeightSemibold];
        title.alignment = NSTextAlignmentCenter;
        controls = @[title];
    }
    const CGFloat padding = 10;
    const CGFloat height = 22;
    const CGFloat gap = 8;
    NSView *content = [NSView new];
    CGFloat x = padding;
    for (NSControl *control in controls) {
        [control sizeToFit];
        NSSize size = control.frame.size;
        control.frame = NSMakeRect(x, (height - size.height) / 2, size.width, size.height);
        [content addSubview:control];
        x += size.width + gap;
    }
    const CGFloat width = x - gap + padding;
    content.frame = NSMakeRect(0, 0, width, height);

    NSView<RCGlassEffect> *glass = [[glassClass alloc] initWithFrame:content.bounds];
    if (!glass) {
        return false;
    }
    glass.cornerRadius = height / 2;
    glass.contentView = content;
    NSView *bar = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, width + 6, height)];
    glass.autoresizingMask = NSViewMinYMargin | NSViewMaxYMargin;
    [bar addSubview:glass];

    controller.layoutAttribute = quickShell ? NSLayoutAttributeRight : NSLayoutAttributeLeft;
    controller.view = bar;
    window.titleVisibility = NSWindowTitleHidden;
    [window addTitlebarAccessoryViewController:controller];
    return true;
}

void rc_desktop_configure_titlebar(void *view) {
    NSWindow *window = window_for(view);
    if (!window) return;
    configure_glass_titlebar(window, nil);
    window.collectionBehavior = (window.collectionBehavior & ~NSWindowCollectionBehaviorCanJoinAllSpaces)
        | NSWindowCollectionBehaviorMoveToActiveSpace;
    if (NSApp.activationPolicy != NSApplicationActivationPolicyRegular)
        [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
    managerWindow = window;
    if (!closeMonitor) {
        // The desktop has no File menu. Forward Cmd-W through the same
        // close request as the red button, including the pending edits path.
        closeMonitor = [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskKeyDown
            handler:^NSEvent *(NSEvent *event) {
                NSWindow *manager = managerWindow;
                NSEventModifierFlags modifiers = NSEventModifierFlagCommand | NSEventModifierFlagOption |
                    NSEventModifierFlagControl | NSEventModifierFlagShift;
                if (!manager.isKeyWindow || event.window != manager || manager.attachedSheet ||
                    (event.modifierFlags & modifiers) != NSEventModifierFlagCommand ||
                    ![event.charactersIgnoringModifiers.lowercaseString isEqualToString:@"w"]) return event;
                if (!event.isARepeat) [manager performClose:nil];
                return nil;
            }];
    }
}

static BOOL owns_keyboard(NSWindow *window) {
    return NSApp.isActive && window.isKeyWindow &&
        NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier == getpid();
}

static void request_activation(NSWindow *window) {
    NSUInteger current = ++activationRequest;
    pid_t previous = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
    if (window.isMiniaturized) [window deminiaturize:nil];
    if (NSApp.isHidden) [NSApp unhide:nil];
    [NSApp activateIgnoringOtherApps:YES];
    [window makeKeyAndOrderFront:nil];

    // Even a key window can belong to a background app. Retry on the next
    // turn after the native toolbar and activation policy have settled.
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 100 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{
        if (current != activationRequest || !window.isVisible || window.isMiniaturized ||
            window.attachedSheet || owns_keyboard(window)) return;
        pid_t front = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
        if (front && front != previous && front != getpid()) return;
        [NSApp activateIgnoringOtherApps:YES];
        [window makeKeyAndOrderFront:nil];
        if (owns_keyboard(window)) return;

        NSURL *url = NSBundle.mainBundle.bundleURL;
        if (![url.pathExtension isEqualToString:@"app"]) return;
        NSWorkspaceOpenConfiguration *options = [NSWorkspaceOpenConfiguration configuration];
        options.activates = YES;
        options.createsNewApplicationInstance = NO;
        NSAppleEventDescriptor *event = [NSAppleEventDescriptor appleEventWithEventClass:kCoreEventClass
            eventID:kAEReopenApplication targetDescriptor:[NSAppleEventDescriptor descriptorWithProcessIdentifier:getpid()]
            returnID:kAutoGenerateReturnID transactionID:kAnyTransactionID];
        [event setParamDescriptor:[NSAppleEventDescriptor descriptorWithBoolean:YES] forKeyword:'RcFo'];
        options.appleEvent = event;
        [NSWorkspace.sharedWorkspace openApplicationAtURL:url configuration:options
            completionHandler:^(NSRunningApplication *app, NSError *error) {
                if (error || app.processIdentifier != getpid()) return;
                dispatch_async(dispatch_get_main_queue(), ^{
                    if (current == activationRequest && window.isVisible && !window.isMiniaturized &&
                        !window.attachedSheet && app.isActive) [window makeKeyAndOrderFront:nil];
                });
            }];
    });
}

bool rc_desktop_visible(void *view) {
    return window_for(view).isVisible;
}

bool rc_desktop_blocks_update(void *view) {
    NSWindow *window = window_for(view);
    // A Slint window may still be mapped after AppKit orders it out.
    // Preserve minimized/hidden work and any open sheets.
    return !window || window.isVisible || window.isMiniaturized || NSApp.isHidden || window.attachedSheet;
}

bool rc_desktop_active(void *view) {
    return owns_keyboard(window_for(view));
}

static void activate_self(void) {
    if (@available(macOS 14.0, *)) {
        [NSApp activate];
    } else {
        [NSApp activateIgnoringOtherApps:YES];
    }
}

void rc_desktop_activate(void *view) {
    NSWindow *window = window_for(view);
    if (window) request_activation(window);
}

void rc_desktop_show_inactive(void *view) {
    [window_for(view) orderFrontRegardless];
}

bool rc_desktop_topmost(void *view, bool enabled) {
    NSWindow *window = window_for(view);
    if (!window) {
        return false;
    }
    window.level = enabled ? NSFloatingWindowLevel : NSNormalWindowLevel;
    return true;
}

void rc_desktop_position(void *view, int32_t width, int32_t height) {
    NSWindow *window = window_for(view);
    if (!window) {
        return;
    }
    NSPoint cursor = NSEvent.mouseLocation;
    NSScreen *screen = NSScreen.mainScreen;
    for (NSScreen *candidate in NSScreen.screens) {
        if (NSPointInRect(cursor, candidate.frame)) {
            screen = candidate;
            break;
        }
    }
    if (!screen) {
        return;
    }
    NSRect work = screen.visibleFrame;
    const CGFloat margin = 18.0;
    CGFloat frameWidth = MAX(1, MIN(width, NSWidth(work) - margin * 2));
    CGFloat frameHeight = MAX(1, MIN(height, NSHeight(work) - margin * 2));
    NSRect frame = NSMakeRect(NSMaxX(work) - frameWidth - margin, NSMinY(work) + margin,
                             frameWidth, frameHeight);
    [window setFrame:frame display:YES];
}

bool rc_desktop_size(void *view, int32_t *width, int32_t *height) {
    NSWindow *window = window_for(view);
    if (!window) {
        return false;
    }
    *width = (int32_t)NSWidth(window.frame);
    *height = (int32_t)NSHeight(window.frame);
    return true;
}

bool rc_desktop_composing(void) {
    id responder = NSApp.keyWindow.firstResponder;
    return [responder respondsToSelector:@selector(hasMarkedText)]
           && [(id<NSTextInputClient>)responder hasMarkedText];
}

int32_t rc_desktop_frontmost(uintptr_t *window) {
    pid_t pid = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
    *window = pid == getpid() ? (uintptr_t)(__bridge void *)NSApp.keyWindow : 0;
    return pid;
}

void rc_desktop_restore(int32_t pid, uintptr_t window) {
    if (pid == getpid()) {
        for (NSWindow *candidate in NSApp.windows) {
            if ((uintptr_t)(__bridge void *)candidate == window && candidate.isVisible) {
                activate_self();
                [candidate makeKeyAndOrderFront:nil];
                break;
            }
        }
        return;
    }
    NSRunningApplication *target = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
    if (!target || target.isTerminated) {
        return;
    }
    if (@available(macOS 14.0, *)) {
        [NSApp yieldActivationToApplication:target];
        [target activateWithOptions:0];
    } else {
        [target activateWithOptions:NSApplicationActivateIgnoringOtherApps];
    }
}

bool rc_desktop_keys_released(void) {
    CGEventSourceStateID state = kCGEventSourceStateCombinedSessionState;
    CGEventFlags flags = CGEventSourceFlagsState(state);
    return !(flags & (kCGEventFlagMaskAlternate | kCGEventFlagMaskControl |
                      kCGEventFlagMaskCommand | kCGEventFlagMaskShift |
                      kCGEventFlagMaskSecondaryFn))
           && !CGEventSourceKeyState(state, kVK_Return)
           && !CGEventSourceKeyState(state, kVK_ANSI_KeypadEnter);
}

bool rc_desktop_paste(int32_t pid) {
    if (NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier != pid) {
        return false;
    }
    if (!AXIsProcessTrusted()) {
        // Request permission only after an explicit paste action, once per launch.
        static bool requested = false;
        if (!requested) {
            requested = true;
            AXIsProcessTrustedWithOptions(
                (__bridge CFDictionaryRef)@{(__bridge NSString *)kAXTrustedCheckOptionPrompt: @YES});
        }
        return false;
    }
    CGEventRef down = CGEventCreateKeyboardEvent(NULL, kVK_ANSI_V, true);
    CGEventRef up = CGEventCreateKeyboardEvent(NULL, kVK_ANSI_V, false);
    if (!down || !up) {
        if (down) CFRelease(down);
        if (up) CFRelease(up);
        return false;
    }
    CGEventSetFlags(down, kCGEventFlagMaskCommand);
    CGEventSetFlags(up, kCGEventFlagMaskCommand);
    CGEventPostToPid(pid, down);
    CGEventPostToPid(pid, up);
    CFRelease(down);
    CFRelease(up);
    return true;
}

bool rc_desktop_startup_supported(void) {
    if (@available(macOS 13.0, *)) {
        return [NSBundle.mainBundle.bundlePath.pathExtension isEqualToString:@"app"];
    }
    return false;
}

bool rc_desktop_startup_needs_approval(void) {
    if (rc_is_worker()) return send_host(RcApproval, 0, 0) == 1;
    if (@available(macOS 13.0, *)) {
        return rc_desktop_startup_supported() &&
               SMAppService.mainAppService.status == SMAppServiceStatusRequiresApproval;
    }
    return false;
}

int32_t rc_desktop_set_startup(bool enabled) {
    if (rc_is_worker()) return send_host(RcLogin, enabled, 0);
    @autoreleasepool {
        if (@available(macOS 13.0, *)) {
            if (!rc_desktop_startup_supported()) {
                return -1;
            }
            SMAppService *service = SMAppService.mainAppService;
            SMAppServiceStatus status = service.status;
            if (enabled && (status == SMAppServiceStatusEnabled ||
                            status == SMAppServiceStatusRequiresApproval)) {
                return 0;
            }
            if (!enabled && (status == SMAppServiceStatusNotRegistered ||
                             status == SMAppServiceStatusNotFound)) {
                return 0;
            }
            NSError *error = nil;
            BOOL ok = enabled ? [service registerAndReturnError:&error]
                              : [service unregisterAndReturnError:&error];
            return ok ? 0 : (error ? (int32_t)error.code : -2);
        }
    }
    return -1;
}

bool rc_desktop_app_icon(const char *path, uint8_t *rgba, size_t size) {
    @autoreleasepool {
        NSString *file = [NSFileManager.defaultManager stringWithFileSystemRepresentation:path
                                                                                  length:strlen(path)];
        NSImage *icon = [NSWorkspace.sharedWorkspace iconForFile:file];
        if (!icon) {
            return false;
        }
        // Core Graphics writes premultiplied RGBA. Convert back for Slint's Image.
        CGColorSpaceRef colors = CGColorSpaceCreateDeviceRGB();
        CGContextRef context = CGBitmapContextCreate(rgba, size, size, 8, size * 4, colors,
            kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
        CGColorSpaceRelease(colors);
        if (!context) {
            return false;
        }
        NSRect rect = NSMakeRect(0, 0, size, size);
        CGImageRef image = [icon CGImageForProposedRect:&rect context:nil hints:nil];
        if (image) {
            CGContextDrawImage(context, NSRectToCGRect(rect), image);
            for (size_t offset = 0; offset < size * size * 4; offset += 4) {
                uint8_t alpha = rgba[offset + 3];
                if (alpha) {
                    for (size_t channel = 0; channel < 3; channel++) {
                        rgba[offset + channel] = (uint8_t)(rgba[offset + channel] * 255 / alpha);
                    }
                }
            }
        }
        CGContextRelease(context);
        return image != NULL;
    }
}

#include "resident.inc"

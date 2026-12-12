// Included by desktop.m so the launcher uses the same Carbon and AppKit shell.
#import <sys/file.h>
#import <fcntl.h>

static RCDesktopShell *residentShell;
static NSString *portName;
static BOOL switching;
static pid_t desktopPID;
static pid_t queuedTarget;
static NSTimeInterval switchDeadline;
static NSPanel *switchHint;
static BOOL stopping;
static pid_t terminatingCandidate;
static NSTimeInterval recoveryRetryUntil;
static BOOL recoveryNetworked;
static uint32_t registeredModifiers, registeredKey;
static NSString *desktopID;

extern void rc_bridge_begin(uint32_t sequence);
extern void rc_bridge_end(void);

static NSString *control_name(void) {
    return [NSString stringWithContentsOfURL:rc_state(@"session") encoding:NSUTF8StringEncoding error:NULL];
}

static int32_t send_host(int32_t operation, uint32_t a, uint32_t b) {
    NSString *name = control_name();
    if (!name.length) return -1;
    CFMessagePortRef remote = CFMessagePortCreateRemote(NULL, (__bridge CFStringRef)name);
    if (!remote) return -1;
    uint32_t args[] = {(uint32_t)getpid(), a, b};
    NSData *data = [NSData dataWithBytes:args length:sizeof(args)];
    // A default-mode wait inside a Slint timer can re-enter winit and abort
    // the process. Menu state is one-way. Isolate the other replies from UI events.
    BOOL notify = operation == RcMenu;
    CFDataRef reply = NULL;
    SInt32 result = CFMessagePortSendRequest(remote, operation, (__bridge CFDataRef)data,
        0.15, notify ? 0 : 0.5, notify ? NULL : CFSTR("io.rookieclip.host-reply"),
        notify ? NULL : &reply);
    CFRelease(remote);
    if (notify) return result == kCFMessagePortSuccess ? 0 : -1;
    int32_t value = -1;
    if (result == kCFMessagePortSuccess && reply && CFDataGetLength(reply) == sizeof(value))
        memcpy(&value, CFDataGetBytePtr(reply), sizeof(value));
    if (reply) CFRelease(reply);
    return value;
}

static NSString *build_at(NSURL *url) {
    return [NSDictionary dictionaryWithContentsOfURL:
        [url URLByAppendingPathComponent:@"Contents/Info.plist"]][@"CFBundleVersion"];
}

static BOOL same_desktop(NSRunningApplication *app) {
    return [app.bundleIdentifier isEqualToString:desktopID] &&
        [app.bundleURL.URLByResolvingSymlinksInPath.path isEqualToString:
            rc_worker_url().URLByResolvingSymlinksInPath.path];
}

static void launch_desktop(NSString *mode, BOOL networked) {
    NSWorkspaceOpenConfiguration *options = [NSWorkspaceOpenConfiguration configuration];
    options.activates = NO;
    options.createsNewApplicationInstance = YES;
    options.arguments = networked ? @[mode, @"--sync"] : @[mode];
    [NSWorkspace.sharedWorkspace openApplicationAtURL:rc_worker_url() configuration:options
        completionHandler:^(NSRunningApplication * __unused app, NSError *error) {
            if (error) NSLog(@"RookieClip desktop launch failed (%ld)", (long)error.code);
        }];
}

static void deliver(uint32_t event) {
    if (!desktopPID) return;
    NSString *name = [NSString stringWithFormat:@"%@.%d", portName, desktopPID];
    CFMessagePortRef remote = CFMessagePortCreateRemote(NULL, (__bridge CFStringRef)name);
    if (remote) {
        CFMessagePortSendRequest(remote, event, NULL, 0.05, 0, NULL, NULL);
        CFRelease(remote);
    }
}

static void show_hint(void) {
    if (!switchHint) {
        switchHint = [[NSPanel alloc] initWithContentRect:NSMakeRect(0, 0, 258, 48)
            styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel
            backing:NSBackingStoreBuffered defer:NO];
        switchHint.opaque = NO;
        switchHint.backgroundColor = NSColor.clearColor;
        switchHint.hasShadow = YES;
        switchHint.level = NSFloatingWindowLevel;
        switchHint.ignoresMouseEvents = YES;
        NSVisualEffectView *glass = [[NSVisualEffectView alloc] initWithFrame:switchHint.contentView.bounds];
        glass.material = NSVisualEffectMaterialHUDWindow;
        glass.state = NSVisualEffectStateActive;
        glass.wantsLayer = YES;
        glass.layer.cornerRadius = 14;
        glass.layer.masksToBounds = YES;
        NSTextField *label = [NSTextField labelWithString:@"RookieClip 正在更新，稍后自动打开"];
        label.font = [NSFont systemFontOfSize:13 weight:NSFontWeightMedium];
        [label sizeToFit];
        [label setFrameOrigin:NSMakePoint((258 - label.frame.size.width) / 2, (48 - label.frame.size.height) / 2)];
        [glass addSubview:label];
        switchHint.contentView = glass;
    }
    NSRect screen = NSScreen.mainScreen.visibleFrame;
    [switchHint setFrameOrigin:NSMakePoint(NSMaxX(screen) - 282, NSMinY(screen) + 24)];
    [switchHint orderFrontRegardless];
}

static void resident_event(void * __unused context, uint32_t event) {
    if (event == RcExit) {
        if (!switching) deliver(RcQuit);
        return;
    }
    if (event == RcQuit) {
        if (switching) { stopping = YES; return; }
        deliver(RcQuit);
        [NSApp terminate:nil];
        return;
    }
    if (switching || !desktopPID) {
        if (event == RcHotkey || event == RcTrayOpen || event == RcReopen) {
            queuedTarget = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
            if (switching) show_hint();
        }
        return;
    }
    deliver(event);
}

static CFDataRef receive_event(CFMessagePortRef __unused port, SInt32 event, CFDataRef __unused data, void *context) {
    RCDesktopShell *shell = (__bridge RCDesktopShell *)context;
    if (event >= RcHotkey && event <= RcQuickDismiss) [shell emit:(uint32_t)event];
    return NULL;
}

static BOOL start_port(NSString *name, CFMessagePortCallBack callback, void *context) {
    CFMessagePortContext state = {0, context, NULL, NULL, NULL};
    bridge = CFMessagePortCreateLocal(NULL, (__bridge CFStringRef)name, callback, &state, NULL);
    if (!bridge) return NO;
    CFRunLoopSourceRef source = CFMessagePortCreateRunLoopSource(NULL, bridge, 0);
    CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopCommonModes);
    CFRelease(source);
    return YES;
}

static void finish_switch(void) {
    switching = NO;
    terminatingCandidate = 0;
    rc_bridge_end();
    [switchHint orderOut:nil];
    if (stopping) {
        deliver(RcQuit);
        [NSApp terminate:nil];
        return;
    }
    if (queuedTarget && queuedTarget == NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier)
        deliver(RcHotkey);
    queuedTarget = 0;
}

static CFDataRef receive_command(CFMessagePortRef __unused port, SInt32 operation, CFDataRef data, void * __unused context) {
    if (!data || CFDataGetLength(data) != 3 * sizeof(uint32_t)) return NULL;
    uint32_t args[3];
    memcpy(args, CFDataGetBytePtr(data), sizeof(args));
    pid_t pid = (pid_t)args[0];
    if (!same_desktop([NSRunningApplication runningApplicationWithProcessIdentifier:pid])) return NULL;
    int32_t result = 0;
    switch (operation) {
        case RcRegister:
            if (registeredModifiers != args[1] || registeredKey != args[2]) {
                rc_desktop_clear_hotkey((__bridge void *)residentShell);
                registeredModifiers = registeredKey = 0;
                if (rc_desktop_register_hotkey((__bridge void *)residentShell, args[1], args[2])) {
                    registeredModifiers = args[1];
                    registeredKey = args[2];
                }
            }
            result = registeredKey != 0;
            break;
        case RcMenu:
            rc_desktop_update_tray_menu((__bridge void *)residentShell, args[1] & 1, args[1] & 2, args[1] & 4);
            rc_desktop_set_private_mode((__bridge void *)residentShell, args[1] & 8);
            break;
        case RcLogin: result = rc_desktop_set_startup(args[1] != 0); break;
        case RcApproval: result = rc_desktop_startup_needs_approval(); break;
        case RcReady:
            desktopPID = pid;
            [@{@"host":@(getpid()), @"desktop":@(pid), @"build":build_at(rc_worker_url()) ?: @""}
                writeToURL:rc_state(@"ready.plist") atomically:YES];
            finish_switch();
            [NSFileManager.defaultManager removeItemAtURL:rc_state(@"pending.plist") error:NULL];
            break;
        case RcSwitch:
            if (desktopPID != pid || switching) return NULL;
            recoveryRetryUntil = 0;
            switching = YES;
            switchDeadline = NSProcessInfo.processInfo.systemUptime + 90;
            rc_bridge_begin(args[1]);
            break;
        case RcCancel:
            if (desktopPID == pid) finish_switch();
            break;
        case RcStop:
            if (desktopPID == pid && !switching) {
                desktopPID = 0;
                dispatch_async(dispatch_get_main_queue(), ^{ [NSApp terminate:nil]; });
            }
            break;
        default: return NULL;
    }
    return CFDataCreate(NULL, (const UInt8 *)&result, sizeof(result));
}

static BOOL install_seed(NSURL *app, NSURL *destination) {
    NSFileManager *files = NSFileManager.defaultManager;
    if ([files fileExistsAtPath:destination.path]) return rc_valid_app(destination, desktopID);
    NSURL *seed = [[app URLByAppendingPathComponent:@"Contents/Helpers"]
        URLByAppendingPathComponent:destination.lastPathComponent];
    if (!rc_valid_app(seed, desktopID)) return NO;
    NSURL *stage = rc_state(NSUUID.UUID.UUIDString);
    BOOL ok = [files copyItemAtURL:seed toURL:stage error:NULL] &&
        renamex_np(stage.fileSystemRepresentation, destination.fileSystemRepresentation, RENAME_EXCL) == 0;
    if (!ok) [files removeItemAtURL:stage error:NULL];
    return rc_valid_app(destination, desktopID);
}

static BOOL recover_desktop(void) {
    NSURL *previous = rc_state(@"Previous.app");
    NSURL *worker = rc_worker_url();
    NSDictionary *pending = [NSDictionary dictionaryWithContentsOfURL:rc_state(@"pending.plist")];
    if (!pending || !rc_valid_app(previous, desktopID) ||
        ![build_at(previous) isEqualToString:pending[@"from"]]) return NO;
    NSString *bad = build_at(worker);
    if (bad && ![bad isEqualToString:pending[@"from"]] && ![bad isEqualToString:pending[@"to"]]) return NO;
    if (bad && [bad isEqualToString:pending[@"to"]]) {
        [bad writeToURL:rc_state(@"rejected") atomically:YES encoding:NSUTF8StringEncoding error:NULL];
    }
    if (renamex_np(previous.fileSystemRepresentation, worker.fileSystemRepresentation,
                   [NSFileManager.defaultManager fileExistsAtPath:worker.path] ? RENAME_SWAP : RENAME_EXCL)) return NO;
    [NSFileManager.defaultManager removeItemAtURL:rc_state(@"pending.plist") error:NULL];
    recoveryNetworked = [pending[@"networked"] boolValue];
    recoveryRetryUntil = NSProcessInfo.processInfo.systemUptime + 45;
    launch_desktop(@"--panel", recoveryNetworked);
    return YES;
}

static void supervise_desktop(void) {
    NSRunningApplication *live = nil;
    for (NSRunningApplication *app in [NSRunningApplication runningApplicationsWithBundleIdentifier:desktopID]) {
        if (same_desktop(app) && !app.isTerminated) { live = app; break; }
    }
    if (!switching) {
        if (desktopPID && !live) {
            // RcStop clears desktopPID on an intentional exit. Give a restored
            // desktop one retry for an early crash after the ready handshake.
            NSTimeInterval now = NSProcessInfo.processInfo.systemUptime;
            if (now < recoveryRetryUntil && !stopping) {
                recoveryRetryUntil = 0;
                desktopPID = 0;
                switchDeadline = now + 35;
                [NSFileManager.defaultManager removeItemAtURL:rc_state(@"ready.plist") error:NULL];
                NSLog(@"RookieClip restored desktop exited early, retrying once");
                launch_desktop(@"--panel", recoveryNetworked);
            } else {
                [NSApp terminate:nil];
            }
        }
        if (!desktopPID && NSProcessInfo.processInfo.systemUptime >= switchDeadline) {
            NSLog(@"RookieClip desktop did not reach startup readiness");
            [NSApp terminate:nil];
        }
        return;
    }
    NSTimeInterval now = NSProcessInfo.processInfo.systemUptime;
    if (live && live.processIdentifier == desktopPID) {
        if (now >= switchDeadline) {
            [NSFileManager.defaultManager removeItemAtURL:rc_state(@"pending.plist") error:NULL];
            finish_switch();
        }
        return;
    }
    if (desktopPID) {
        desktopPID = 0;
        switchDeadline = now + 35;
    }
    if (now < switchDeadline) return;
    if (live) {
        if (terminatingCandidate != live.processIdentifier) {
            terminatingCandidate = live.processIdentifier;
            [live terminate];
        } else if (same_desktop(live) && !live.isTerminated &&
                   [NSFileManager.defaultManager fileExistsAtPath:rc_state(@"pending.plist").path]) {
            [live forceTerminate];
        }
        switchDeadline = now + 5;
        return;
    }
    if (!recover_desktop()) {
        NSLog(@"RookieClip update: cannot restore previous desktop");
        [NSApp terminate:nil];
        return;
    }
    switchDeadline = now + 35;
}

static void move_legacy_paste(void) {
    NSFileManager *files = NSFileManager.defaultManager;
    NSURL *legacy = rc_sibling_app(NSBundle.mainBundle, @"RookieClipPasteHost");
    if (!legacy) return;
    NSURL *destination = rc_state(legacy.lastPathComponent);
    if (![files fileExistsAtPath:legacy.path] || [files fileExistsAtPath:destination.path]) return;
    NSNumber *isLink = nil;
    if (![legacy getResourceValue:&isLink forKey:NSURLIsSymbolicLinkKey error:NULL] || isLink.boolValue) return;
    NSString *identifier = [desktopID stringByAppendingString:@".paste-host"];
    if (!rc_valid_app(legacy, identifier)) return;
    NSBundle *old = [NSBundle bundleWithURL:legacy];
    if (![[old objectForInfoDictionaryKey:@"RookieClipDesktopBundleID"] isEqualToString:desktopID] ||
        ![[old objectForInfoDictionaryKey:@"RookieClipDesktopApp"] isEqualToString:rc_worker_url().lastPathComponent])
        return;
    for (NSRunningApplication *app in [NSRunningApplication runningApplicationsWithBundleIdentifier:identifier]) {
        if ([app.bundleURL.URLByResolvingSymlinksInPath.path isEqualToString:legacy.URLByResolvingSymlinksInPath.path])
            [app terminate];
    }
    if (![files moveItemAtURL:legacy toURL:destination error:NULL])
        NSLog(@"RookieClip could not migrate the previous paste helper");
}

// Called before the Slint window or any clipboard thread is created.
int32_t rc_resident_start(bool hidden, bool networked) {
    @autoreleasepool {
        NSBundle *bundle = NSBundle.mainBundle;
        const char *isolated = getenv("ROOKIECLIP_DB_PATH");
        if (!rc_runtime() || (isolated && *isolated)) return 0;
        if (rc_is_worker()) {
            NSString *name = control_name();
            CFMessagePortRef port = name.length ? CFMessagePortCreateRemote(NULL, (__bridge CFStringRef)name) : NULL;
            if (port) { CFRelease(port); return 0; }
            NSString *launcher = [NSString stringWithContentsOfURL:rc_state(@"launcher-path")
                encoding:NSUTF8StringEncoding error:NULL];
            if (!launcher.length) return -1;
            NSURL *url = [NSURL fileURLWithPath:launcher];
            if (!rc_valid_app(url, [bundle.bundleIdentifier stringByAppendingString:@".launcher"])) return -1;
            NSWorkspaceOpenConfiguration *options = [NSWorkspaceOpenConfiguration configuration];
            options.activates = NO;
            options.arguments = @[hidden ? @"--panel" : @"--popup"];
            rc_desktop_prepare();
            [NSWorkspace.sharedWorkspace openApplicationAtURL:url configuration:options
                completionHandler:^(NSRunningApplication * __unused app, NSError * __unused error) {
                    [NSApp terminate:nil];
                }];
            [NSApplication.sharedApplication run];
            return 1;
        }
        NSFileManager *files = NSFileManager.defaultManager;
        NSURL *outer = bundle.bundleURL;
        desktopID = [bundle objectForInfoDictionaryKey:@"RookieClipDesktopBundleID"];
        if (!desktopID || ![files createDirectoryAtURL:rc_runtime() withIntermediateDirectories:YES
                    attributes:@{NSFilePosixPermissions:@(0700)} error:NULL]) return -1;
        int lock = open(rc_state(@"launcher.lock").fileSystemRepresentation,
                        O_CREAT | O_RDWR | O_CLOEXEC | O_NOFOLLOW, 0600);
        if (lock < 0) return -1;
        if (flock(lock, LOCK_EX | LOCK_NB)) {
            close(lock);
            if (!hidden) [@"Q" writeToURL:rc_state(@"reopen") atomically:YES encoding:NSUTF8StringEncoding error:NULL];
            return 1;
        }
        if (!rc_is_launcher()) {
            // Sparkle on beta.9–11 updates the original app in place. Prepare
            // the worker first and atomically exchange the entry point last.
            NSURL *template = [outer URLByAppendingPathComponent:@"Contents/Helpers/RookieClip Launcher.app"];
            NSURL *stage = [outer.URLByDeletingLastPathComponent URLByAppendingPathComponent:
                [NSString stringWithFormat:@".rookieclip-%@.app", NSUUID.UUID.UUIDString]];
            NSURL *target = rc_worker_url();
            if ([outer.URLByDeletingLastPathComponent.lastPathComponent isEqualToString:@"Helpers"] ||
                ![files isWritableFileAtPath:outer.URLByDeletingLastPathComponent.path] ||
                !rc_valid_app(template, [desktopID stringByAppendingString:@".launcher"])) {
                close(lock);
                return 0;
            }
            if (![files fileExistsAtPath:target.path]) {
                NSURL *copy = rc_state(NSUUID.UUID.UUIDString);
                if (!rc_valid_app(outer, desktopID) || ![files copyItemAtURL:outer toURL:copy error:NULL] ||
                    renamex_np(copy.fileSystemRepresentation, target.fileSystemRepresentation, RENAME_EXCL)) {
                    [files removeItemAtURL:copy error:NULL];
                    close(lock);
                    return 0;
                }
            }
            if (!rc_valid_app(target, desktopID) || ![files copyItemAtURL:template toURL:stage error:NULL] ||
                renamex_np(stage.fileSystemRepresentation, outer.fileSystemRepresentation, RENAME_SWAP)) {
                [files removeItemAtURL:stage error:NULL];
                close(lock);
                return 0;
            }
            close(lock);
            rc_desktop_prepare();
            NSWorkspaceOpenConfiguration *options = [NSWorkspaceOpenConfiguration configuration];
            options.activates = NO;
            options.createsNewApplicationInstance = YES;
            NSString *mode = hidden ? @"--panel" : @"--popup";
            options.arguments = networked ? @[mode, @"--sync"] : @[mode];
            [NSWorkspace.sharedWorkspace openApplicationAtURL:outer configuration:options
                completionHandler:^(NSRunningApplication * __unused app, NSError *error) {
                    if (!error) {
                        [files removeItemAtURL:stage error:NULL];
                    } else {
                        renamex_np(stage.fileSystemRepresentation, outer.fileSystemRepresentation, RENAME_SWAP);
                    }
                    [NSApp terminate:nil];
                }];
            [NSApplication.sharedApplication run];
            return 1;
        }
        if (!install_seed(outer, rc_worker_url())) {
            if ([files fileExistsAtPath:rc_state(@"pending.plist").path] &&
                rc_valid_app(rc_state(@"Previous.app"), desktopID)) {
                NSURL *worker = rc_worker_url();
                NSURL *previous = rc_state(@"Previous.app");
                if (renamex_np(previous.fileSystemRepresentation, worker.fileSystemRepresentation,
                        [files fileExistsAtPath:worker.path] ? RENAME_SWAP : RENAME_EXCL)) {
                    close(lock);
                    return -1;
                }
                [files removeItemAtURL:rc_state(@"pending.plist") error:NULL];
            } else { close(lock); return -1; }
        }
        [outer.path writeToURL:rc_state(@"launcher-path") atomically:YES encoding:NSUTF8StringEncoding error:NULL];
        move_legacy_paste();
        portName = [@"io.rookieclip." stringByAppendingString:NSUUID.UUID.UUIDString];
        if (!start_port(portName, receive_command, NULL) ||
            ![portName writeToURL:rc_state(@"session") atomically:YES encoding:NSUTF8StringEncoding error:NULL]) {
            close(lock);
            return -1;
        }
        [files removeItemAtURL:rc_state(@"ready.plist") error:NULL];
        rc_desktop_prepare();
        residentShell = CFBridgingRelease(rc_desktop_create(resident_event, NULL));
        [NSTimer scheduledTimerWithTimeInterval:0.25 repeats:YES block:^(NSTimer * __unused timer) {
            if ([files fileExistsAtPath:rc_state(@"reopen").path]) {
                [files removeItemAtURL:rc_state(@"reopen") error:NULL];
                resident_event(NULL, RcReopen);
            }
            supervise_desktop();
        }];
        switching = [files fileExistsAtPath:rc_state(@"pending.plist").path];
        switchDeadline = NSProcessInfo.processInfo.systemUptime + 35;
        launch_desktop(hidden ? @"--panel" : @"--popup", networked);
        [NSApplication.sharedApplication run];
        close(lock);
        return 1;
    }
}

bool rc_resident_probing(void) {
    return [NSFileManager.defaultManager fileExistsAtPath:rc_state(@"pending.plist").path];
}
bool rc_resident_worker(void) { return rc_is_worker(); }
bool rc_resident_ready(void) { return !rc_is_worker() || send_host(RcReady, 0, 0) == 0; }
void rc_resident_stop(void) { if (rc_is_worker()) send_host(RcStop, 0, 0); }
bool rc_resident_switch(uint32_t sequence) { return send_host(RcSwitch, sequence, 0) == 0; }
void rc_resident_cancel(void) { if (rc_is_worker()) send_host(RcCancel, 0, 0); }

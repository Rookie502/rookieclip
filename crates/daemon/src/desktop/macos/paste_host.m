#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <Carbon/Carbon.h>
#import <Security/Security.h>
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <string.h>
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <dispatch/dispatch.h>
#include <unistd.h>
#include "paste_ipc.h"

// This is a separate application in the user's graphical session. It is
// installed once and does not load code from the updatable desktop app.
@interface RCPasteHost : NSObject <NSApplicationDelegate>
@property(nonatomic, strong) NSURL *clientURL;
@property(nonatomic, copy) NSString *clientID;
@property(nonatomic, copy) NSString *socketPath;
@property(nonatomic, strong) dispatch_source_t listener;
@property(nonatomic) int lockFD;
@property(nonatomic, strong) NSRunningApplication *previousExternal;
@property(nonatomic, strong) NSRunningApplication *pasteTarget;
@property(nonatomic) pid_t armedClient;
@property(nonatomic) BOOL prompted;
- (void)activated:(NSNotification *)notification;
- (uint8_t)paste:(RCPasteRequest)request fromClient:(pid_t)peer;
@end

static bool private_directory(NSString *path) {
    const char *name = path.fileSystemRepresentation;
    if (mkdir(name, 0700) != 0 && errno != EEXIST) return false;
    struct stat info;
    return lstat(name, &info) == 0 && S_ISDIR(info.st_mode) &&
        info.st_uid == geteuid() && (info.st_mode & 0077) == 0;
}

static bool validates_client_code(pid_t pid) {
    NSDictionary *attributes = @{(__bridge NSString *)kSecGuestAttributePid: @(pid)};
    SecCodeRef guest = NULL;
    if (SecCodeCopyGuestWithAttributes(NULL, (__bridge CFDictionaryRef)attributes,
                                      kSecCSDefaultFlags, &guest) != errSecSuccess) return false;
    bool valid = SecCodeCheckValidity(guest, kSecCSDefaultFlags, NULL) == errSecSuccess;
    CFRelease(guest);
    return valid;
}

@implementation RCPasteHost

- (BOOL)isClient:(NSRunningApplication *)app {
    return app && self.clientID && [app.bundleIdentifier isEqualToString:self.clientID] &&
        [app.bundleURL.URLByResolvingSymlinksInPath.path isEqualToString:self.clientURL.path];
}

- (void)rememberActivation:(NSRunningApplication *)app {
    if (!app || app.processIdentifier == getpid()) return;
    if ([self isClient:app]) {
        self.armedClient = app.processIdentifier;
        self.pasteTarget = self.previousExternal;
    } else {
        if (app.processIdentifier != self.pasteTarget.processIdentifier) {
            self.armedClient = 0;
            self.pasteTarget = nil;
        }
        self.previousExternal = app;
    }
}

- (void)activated:(NSNotification *)notification {
    [self rememberActivation:notification.userInfo[NSWorkspaceApplicationKey]];
}

- (uint8_t)paste:(RCPasteRequest)request fromClient:(pid_t)peer {
    uint32_t now = (uint32_t)(uint64_t)(NSDate.date.timeIntervalSince1970 * 1000.0);
    if (request.version != RCPasteProtocolVersion || request.targetPID <= 0 ||
        (uint32_t)(now - request.issuedAtMs) > 600 ||
        peer != self.armedClient ||
        ![self isClient:[NSRunningApplication runningApplicationWithProcessIdentifier:peer]]) return false;
    NSRunningApplication *target = self.pasteTarget;
    self.armedClient = 0;
    self.pasteTarget = nil;
    if (!target || target.isTerminated || target.processIdentifier != request.targetPID ||
        NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier != request.targetPID ||
        (uint32_t)NSPasteboard.generalPasteboard.changeCount != request.pasteboardChange) return false;
    if (!AXIsProcessTrusted()) {
        if (!self.prompted) {
            self.prompted = YES;
            AXIsProcessTrustedWithOptions(
                (__bridge CFDictionaryRef)@{(__bridge NSString *)kAXTrustedCheckOptionPrompt: @YES});
            // A newly granted AX permission can be cached as denied in an
            // already running ad-hoc process. Refresh this helper on its own.
            NSTimeInterval deadline = NSProcessInfo.processInfo.systemUptime + 180;
            [NSTimer scheduledTimerWithTimeInterval:3 repeats:YES block:^(NSTimer *timer) {
                if (AXIsProcessTrusted()) {
                    [timer invalidate];
                    return;
                }
                NSRunningApplication *desktop = [NSRunningApplication
                    runningApplicationWithProcessIdentifier:peer];
                if (![self isClient:desktop] || desktop.isTerminated || NSProcessInfo.processInfo.systemUptime > deadline) {
                    [timer invalidate];
                    self.prompted = NO;
                    return;
                }
                NSTask *probe = [NSTask new];
                probe.executableURL = NSBundle.mainBundle.executableURL;
                probe.arguments = @[@"--check-accessibility"];
                probe.terminationHandler = ^(NSTask *task) {
                    if (task.terminationStatus != 0) return;
                    dispatch_async(dispatch_get_main_queue(), ^{
                        if (!timer.valid) return;
                        [timer invalidate];
                        // The desktop will relaunch this exact installed copy.
                        [NSApp terminate:nil];
                    });
                };
                [probe launchAndReturnError:NULL];
            }];
        }
        return 2; // Access requested; the desktop can explain the next step.
    }
    CGEventRef down = CGEventCreateKeyboardEvent(NULL, kVK_ANSI_V, true);
    CGEventRef up = CGEventCreateKeyboardEvent(NULL, kVK_ANSI_V, false);
    bool sent = false;
    if (down && up &&
        NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier == request.targetPID &&
        (uint32_t)NSPasteboard.generalPasteboard.changeCount == request.pasteboardChange) {
        CGEventSetFlags(down, kCGEventFlagMaskCommand);
        CGEventSetFlags(up, kCGEventFlagMaskCommand);
        CGEventPostToPid(request.targetPID, down);
        CGEventPostToPid(request.targetPID, up);
        sent = true;
    }
    if (down) CFRelease(down);
    if (up) CFRelease(up);
    return sent;
}

- (bool)listen {
    NSString *directory = self.socketPath.stringByDeletingLastPathComponent;
    if (!self.socketPath || !private_directory(directory)) return false;
    struct sockaddr_un address = {.sun_family = AF_UNIX};
    if (strlcpy(address.sun_path, self.socketPath.fileSystemRepresentation,
                sizeof(address.sun_path)) >= sizeof(address.sun_path)) return false;
    address.sun_len = (uint8_t)SUN_LEN(&address);
    NSString *lock = [directory stringByAppendingPathComponent:@"owner"];
    self.lockFD = open(lock.fileSystemRepresentation, O_CREAT | O_RDWR | O_CLOEXEC | O_NOFOLLOW, 0600);
    if (self.lockFD < 0) return false;
    if (flock(self.lockFD, LOCK_EX | LOCK_NB) != 0) {
        close(self.lockFD);
        self.lockFD = -1;
        return false;
    }
    int listener = socket(AF_UNIX, SOCK_STREAM, 0);
    if (listener < 0) return false;
    unlink(address.sun_path);
    if (fcntl(listener, F_SETFL, O_NONBLOCK) == -1 ||
        bind(listener, (const struct sockaddr *)&address, address.sun_len) == -1 ||
        listen(listener, 8) == -1) {
        close(listener);
        return false;
    }
    dispatch_queue_t queue = dispatch_queue_create("rookieclip.paste", DISPATCH_QUEUE_SERIAL);
    self.listener = dispatch_source_create(DISPATCH_SOURCE_TYPE_READ, (uintptr_t)listener, 0, queue);
    __weak RCPasteHost *host = self;
    dispatch_source_set_event_handler(self.listener, ^{
        int peer;
        while ((peer = accept(listener, NULL, NULL)) >= 0) {
            @autoreleasepool {
                uid_t uid;
                gid_t gid;
                pid_t pid = 0;
                socklen_t length = sizeof(pid);
                if (getpeereid(peer, &uid, &gid) == 0 && uid == geteuid() &&
                    getsockopt(peer, SOL_LOCAL, LOCAL_PEERPID, &pid, &length) == 0 && pid > 0) {
                    struct timeval timeout = {.tv_usec = 150000};
                    int noSignal = 1;
                    fcntl(peer, F_SETFL, 0);
                    setsockopt(peer, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout));
                    setsockopt(peer, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof(timeout));
                    setsockopt(peer, SOL_SOCKET, SO_NOSIGPIPE, &noSignal, sizeof(noSignal));
                    RCPasteRequest request;
                    uint8_t response = 0;
                    if (recv(peer, &request, sizeof(request), MSG_WAITALL) == sizeof(request) &&
                        validates_client_code(pid)) {
                        __block uint8_t accepted = 0;
                        dispatch_sync(dispatch_get_main_queue(), ^{
                            RCPasteHost *active = host;
                            accepted = [active paste:request fromClient:pid];
                        });
                        response = accepted;
                    }
                    (void)send(peer, &response, sizeof(response), 0);
                }
                close(peer);
            }
        }
    });
    dispatch_source_set_cancel_handler(self.listener, ^{ close(listener); });
    dispatch_resume(self.listener);
    return true;
}

- (void)applicationDidFinishLaunching:(NSNotification *)notification {
    self.lockFD = -1;
    NSBundle *bundle = NSBundle.mainBundle;
    self.clientURL = rc_sibling_app(bundle, @"RookieClipDesktopApp").URLByResolvingSymlinksInPath;
    self.clientID = [bundle objectForInfoDictionaryKey:@"RookieClipDesktopBundleID"];
    if ([[bundle objectForInfoDictionaryKey:@"RookieClipInstalledHelper"] boolValue]) {
        NSArray<NSString *> *args = NSProcessInfo.processInfo.arguments;
        NSUInteger index = [args indexOfObject:@"--desktop-pid"];
        pid_t pid = index != NSNotFound && index + 1 < args.count ? args[index + 1].intValue : 0;
        NSRunningApplication *desktop = pid > 0 ?
            [NSRunningApplication runningApplicationWithProcessIdentifier:pid] : nil;
        if (![desktop.bundleIdentifier isEqualToString:self.clientID] ||
            ![desktop.bundleURL.lastPathComponent isEqualToString:
                [bundle objectForInfoDictionaryKey:@"RookieClipDesktopApp"]] ||
            !validates_client_code(pid)) {
            [NSApp terminate:nil];
            return;
        }
        self.clientURL = desktop.bundleURL.URLByResolvingSymlinksInPath;
    }
    self.socketPath = rc_paste_socket_path(bundle);
    if (!self.clientURL || !self.clientID || ![self listen]) {
        NSLog(@"RookieClip could not start its local paste service");
        [NSApp terminate:nil];
        return;
    }
    NSWorkspace *workspace = NSWorkspace.sharedWorkspace;
    [workspace.notificationCenter addObserver:self selector:@selector(activated:)
        name:NSWorkspaceDidActivateApplicationNotification object:nil];
    [self rememberActivation:workspace.frontmostApplication];
    if (![NSProcessInfo.processInfo.arguments containsObject:@"--paste-only"]) {
        NSWorkspaceOpenConfiguration *options = [NSWorkspaceOpenConfiguration configuration];
        options.activates = NO;
        options.arguments = @[@"--panel"];
        [workspace openApplicationAtURL:self.clientURL configuration:options
            completionHandler:^(NSRunningApplication * __unused app, NSError *error) {
                if (error) NSLog(@"RookieClip desktop: %@", error);
            }];
    }
}

- (void)applicationWillTerminate:(NSNotification *)notification {
    [NSWorkspace.sharedWorkspace.notificationCenter removeObserver:self];
    if (self.listener) dispatch_source_cancel(self.listener);
    if (self.lockFD >= 0) {
        unlink(self.socketPath.fileSystemRepresentation);
        close(self.lockFD);
    }
}

@end

int main(int argc, const char **argv) {
    if (argc == 2 && strcmp(argv[1], "--check-accessibility") == 0)
        return AXIsProcessTrusted() ? 0 : 1;
    @autoreleasepool {
        NSApplication *application = NSApplication.sharedApplication;
        __attribute__((objc_precise_lifetime)) RCPasteHost *host = [RCPasteHost new];
        application.delegate = host;
        [application setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [application run];
    }
    return 0;
}

#import <Foundation/Foundation.h>
#import <Security/Security.h>
#include <stdbool.h>
#include <stdint.h>

// The framework is optional so the portable executable and regular DMG share a build.
@interface NSObject (RCSparkleController)
- (instancetype)initWithStartingUpdater:(BOOL)start
                        updaterDelegate:(id)delegate
                     userDriverDelegate:(id)userDriverDelegate;
- (id)updater;
- (BOOL)sessionInProgress;
- (NSTimeInterval)updateCheckInterval;
- (void)setUpdateCheckInterval:(NSTimeInterval)interval;
- (void)checkForUpdatesInBackground;
@end

typedef NS_ENUM(uint32_t, RCUpdateStatus) {
    RCUpdateIdle,
    RCUpdateChecking,
    RCUpdateDownloading,
    RCUpdateLatest,
    RCUpdateReady,
    RCUpdateFailed,
};

static NSString *const RestartKey = @"RookieClipPendingUpdateRestart";

@interface RCUpdater : NSObject
@property(nonatomic, strong) id controller;
@property(nonatomic, copy) void (^install)(void);
@property(nonatomic) BOOL installing;
@property(nonatomic) RCUpdateStatus status;
@end

@implementation RCUpdater
- (BOOL)updater:(id)updater willInstallUpdateOnQuit:(id)item
        immediateInstallationBlock:(void (^)(void))install {
    self.install = install;
    self.status = RCUpdateReady;
    return YES;
}

- (void)updater:(id)updater didFindValidUpdate:(id)item {
    self.status = RCUpdateDownloading;
}

- (void)updaterDidNotFindUpdate:(id)updater {
    self.status = RCUpdateLatest;
}

- (void)updater:(id)updater didAbortWithError:(NSError *)error {
    if (error.code != 1001) {
        NSLog(@"RookieClip update stopped (%@, %ld)", error.domain, (long)error.code);
    }
    if (self.installing) {
        [NSUserDefaults.standardUserDefaults removeObjectForKey:RestartKey];
    }
    self.install = nil;
    self.installing = NO;
    // Sparkle 2 uses SUNoUpdateError (1001) to finish a check with no offer.
    self.status = error.code == 1001
        ? RCUpdateLatest : RCUpdateFailed;
}

- (void)updater:(id)updater didFinishUpdateCycleForUpdateCheck:(NSInteger)check error:(NSError *)error {
    if (!error && !self.install && !self.installing &&
        (self.status == RCUpdateChecking || self.status == RCUpdateDownloading)) {
        self.status = RCUpdateIdle;
    }
}
@end

void *rc_macos_update_start(void) {
    @autoreleasepool {
        NSBundle *app = NSBundle.mainBundle;
        if (![app objectForInfoDictionaryKey:@"SUFeedURL"] ||
            ![app objectForInfoDictionaryKey:@"SUPublicEDKey"]) return NULL;
        NSFileManager *files = NSFileManager.defaultManager;
        if (![files isWritableFileAtPath:app.bundlePath] ||
            ![files isWritableFileAtPath:app.bundlePath.stringByDeletingLastPathComponent]) {
            NSLog(@"RookieClip update unavailable: application or enclosing directory is read-only");
            return NULL;
        }
        NSURL *url = [app.privateFrameworksURL URLByAppendingPathComponent:@"Sparkle.framework"];
        if ([app objectForInfoDictionaryKey:@"RookieClipIdentityPublicKey"]) {
            // This build can request TLS signatures. Load only the Sparkle
            // framework sealed into the approved desktop bundle.
            SecStaticCodeRef desktop = NULL;
            if (SecStaticCodeCreateWithPath((__bridge CFURLRef)app.bundleURL, kSecCSDefaultFlags,
                                           &desktop) != errSecSuccess) return NULL;
            OSStatus valid = SecStaticCodeCheckValidity(desktop,
                kSecCSStrictValidate | kSecCSCheckNestedCode, NULL);
            CFRelease(desktop);
            if (valid != errSecSuccess) {
                NSLog(@"RookieClip's packaged Sparkle framework could not be verified");
                return NULL;
            }
        }
        NSBundle *framework = url ? [NSBundle bundleWithURL:url] : nil;
        NSError *error = nil;
        if (![framework loadAndReturnError:&error]) {
            NSLog(@"RookieClip could not load Sparkle: %@", error);
            return NULL;
        }
        Class controllerClass = NSClassFromString(@"SPUStandardUpdaterController");
        RCUpdater *updater = [RCUpdater new];
        updater.controller = [[controllerClass alloc] initWithStartingUpdater:YES
            updaterDelegate:updater userDriverDelegate:nil];
        return updater.controller ? (__bridge_retained void *)updater : NULL;
    }
}

uint32_t rc_macos_update_status(void *context) {
    RCUpdater *state = (__bridge RCUpdater *)context;
    if (state.install || state.installing) return RCUpdateReady;
    if ([[state.controller updater] sessionInProgress] && state.status != RCUpdateDownloading) {
        return RCUpdateChecking;
    }
    return state.status;
}

void rc_macos_update_check_now(void *context) {
    RCUpdater *state = (__bridge RCUpdater *)context;
    id updater = [state.controller updater];
    if (!state.install && !state.installing && ![updater sessionInProgress]) {
        RCUpdateStatus previous = state.status;
        state.status = RCUpdateIdle;
        [updater checkForUpdatesInBackground];
        if (![updater sessionInProgress] && state.status == RCUpdateIdle) state.status = previous;
    }
}

void rc_macos_update_interval(void *context, uint32_t minutes) {
    RCUpdater *state = (__bridge RCUpdater *)context;
    id updater = [state.controller updater];
    NSTimeInterval seconds = minutes * 60.0;
    if ([updater updateCheckInterval] != seconds) {
        [updater setUpdateCheckInterval:seconds];
    }
}

bool rc_macos_update_ready(void *context) {
    RCUpdater *updater = (__bridge RCUpdater *)context;
    return updater.install != nil && !updater.installing;
}

bool rc_macos_update_installing(void *context) {
    return ((__bridge RCUpdater *)context).installing;
}

bool rc_macos_update_install(void *context, bool networked) {
    @autoreleasepool {
        RCUpdater *updater = (__bridge RCUpdater *)context;
        if (!rc_macos_update_ready(context)) return false;
        NSString *build = [NSBundle.mainBundle objectForInfoDictionaryKey:@"CFBundleVersion"];
        if (!build) return false;
        [NSUserDefaults.standardUserDefaults setObject:@{
            @"build": build, @"time": NSDate.date, @"networked": @(networked)
        } forKey:RestartKey];
        void (^install)(void) = updater.install;
        updater.install = nil;
        updater.installing = YES;
        install();
        return true;
    }
}

uint32_t rc_macos_update_relaunch_mode(void) {
    @autoreleasepool {
        NSUserDefaults *defaults = NSUserDefaults.standardUserDefaults;
        NSDictionary *pending = [defaults dictionaryForKey:RestartKey];
        NSString *build = [NSBundle.mainBundle objectForInfoDictionaryKey:@"CFBundleVersion"];
        NSDate *time = pending[@"time"];
        if (!pending || !build || !time) return 0;
        if ([time timeIntervalSinceNow] < -600) {
            [defaults removeObjectForKey:RestartKey];
            return 0;
        }
        if ([build isEqualToString:pending[@"build"]]) return 0;
        [defaults removeObjectForKey:RestartKey];
        return [pending[@"networked"] boolValue] ? 2 : 1;
    }
}

void rc_macos_update_destroy(void *context) {
    @autoreleasepool {
        (void)CFBridgingRelease(context);
    }
}

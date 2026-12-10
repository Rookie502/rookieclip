#import <Foundation/Foundation.h>
#include <stdbool.h>
#include <stdint.h>

// The framework is optional so the portable executable and regular DMG share a build.
@interface NSObject (RCSparkleController)
- (instancetype)initWithStartingUpdater:(BOOL)start
                        updaterDelegate:(id)delegate
                     userDriverDelegate:(id)userDriverDelegate;
@end

static NSString *const RestartKey = @"RookieClipPendingUpdateRestart";

@interface RCUpdater : NSObject
@property(nonatomic, strong) id controller;
@property(nonatomic, copy) void (^install)(void);
@property(nonatomic) BOOL installing;
@end

@implementation RCUpdater
- (BOOL)updater:(id)updater willInstallUpdateOnQuit:(id)item
        immediateInstallationBlock:(void (^)(void))install {
    self.install = install;
    return YES;
}

- (void)updater:(id)updater didAbortWithError:(NSError *)error {
    if (self.installing) {
        [NSUserDefaults.standardUserDefaults removeObjectForKey:RestartKey];
    }
    self.install = nil;
    self.installing = NO;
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
            return NULL;
        }
        NSURL *url = [app.privateFrameworksURL URLByAppendingPathComponent:@"Sparkle.framework"];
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

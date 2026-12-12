#import <Foundation/Foundation.h>

// The installer and the Sparkle payload share one desktop bundle identifier.
// The fixed launcher has its own identity and stays outside Sparkle's target.
static NSURL *rc_runtime(void) {
    NSBundle *bundle = NSBundle.mainBundle;
    NSString *name = [bundle objectForInfoDictionaryKey:@"RookieClipRuntime"];
    if (!name.length || ![name isEqualToString:name.lastPathComponent]) return nil;
    NSURL *base = [NSFileManager.defaultManager URLsForDirectory:NSApplicationSupportDirectory
        inDomains:NSUserDomainMask].firstObject;
    return [[base URLByAppendingPathComponent:name] URLByAppendingPathComponent:@"Desktop"];
}

static BOOL rc_is_launcher(void) {
    return [[NSBundle.mainBundle objectForInfoDictionaryKey:@"RookieClipLauncher"] boolValue];
}

static NSURL *rc_worker_url(void) {
    NSString *name = [NSBundle.mainBundle objectForInfoDictionaryKey:@"RookieClipRuntime"];
    return [rc_runtime() URLByAppendingPathComponent:[name stringByAppendingPathExtension:@"app"]];
}

static BOOL rc_is_worker(void) {
    return !rc_is_launcher() && rc_runtime() &&
        [NSBundle.mainBundle.bundleURL.URLByResolvingSymlinksInPath.path
            isEqualToString:rc_worker_url().URLByResolvingSymlinksInPath.path];
}

static NSURL *rc_state(NSString *name) {
    return [rc_runtime() URLByAppendingPathComponent:name];
}

static BOOL rc_valid_app(NSURL *url, NSString *identifier) {
    if (!url || !identifier.length) return NO;
    NSDictionary *info = [NSDictionary dictionaryWithContentsOfURL:
        [url URLByAppendingPathComponent:@"Contents/Info.plist"]];
    if (![info[@"CFBundleIdentifier"] isEqualToString:identifier]) return NO;
    SecStaticCodeRef code = NULL;
    if (SecStaticCodeCreateWithPath((__bridge CFURLRef)url, kSecCSDefaultFlags, &code) != errSecSuccess) return NO;
    BOOL valid = SecStaticCodeCheckValidity(code, kSecCSStrictValidate | kSecCSCheckNestedCode, NULL) == errSecSuccess;
    CFRelease(code);
    return valid;
}

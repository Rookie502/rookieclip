#import <Foundation/Foundation.h>
#import <Security/Security.h>
#include <stdbool.h>
#include <errno.h>
#include <stdio.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/xattr.h>
#include <bsm/audit.h>

static BOOL isHost(NSBundle *bundle) {
    return [[bundle objectForInfoDictionaryKey:@"RookieClipIdentityIsHost"] boolValue];
}

static NSString *hostName(NSBundle *bundle) {
    NSString *name = [bundle objectForInfoDictionaryKey:@"RookieClipIdentityPeer"];
    return [name isKindOfClass:NSString.class] && name.length &&
        [name isEqualToString:name.lastPathComponent] ? name : nil;
}

static NSURL *peerURL(NSBundle *bundle, BOOL bundled) {
    NSString *name = hostName(bundle);
    if (!name || isHost(bundle)) return nil;
    if (bundled) {
        return [[bundle.bundleURL URLByAppendingPathComponent:@"Contents/Helpers"]
            URLByAppendingPathComponent:name];
    }
    NSString *directory = [bundle objectForInfoDictionaryKey:@"CFBundleName"];
    if (![directory isKindOfClass:NSString.class] || !directory.length ||
        ![directory isEqualToString:directory.lastPathComponent]) return nil;
    NSURL *support = [NSFileManager.defaultManager URLsForDirectory:NSApplicationSupportDirectory
         inDomains:NSUserDomainMask].firstObject;
    return [[[support URLByAppendingPathComponent:directory] URLByAppendingPathComponent:@"Helpers"]
        URLByAppendingPathComponent:name];
}

bool rc_identity_configured(void) {
    @autoreleasepool {
        return [NSBundle.mainBundle objectForInfoDictionaryKey:@"RookieClipIdentityPublicKey"] != nil;
    }
}

bool rc_identity_config(int part, char *value, size_t size) {
    @autoreleasepool {
        NSBundle *bundle = NSBundle.mainBundle;
        NSString *string = nil;
        if (part == 0) {
            NSString *name = [bundle objectForInfoDictionaryKey:@"RookieClipIdentitySocket"];
            if ([name isKindOfClass:NSString.class] && name.length && [name isEqualToString:name.lastPathComponent]) {
                string = [NSTemporaryDirectory() stringByAppendingPathComponent:name];
            }
        } else if (part == 1) {
            string = [bundle objectForInfoDictionaryKey:@"RookieClipIdentityPublicKey"];
        } else if (part == 2) {
            string = peerURL(bundle, NO).path;
        }
        return [string isKindOfClass:NSString.class] && strlcpy(value, string.UTF8String, size) < size;
    }
}

static bool readProof(NSURL *url, uint8_t *proof, size_t size) {
    const char *path = [url URLByAppendingPathComponent:@"Contents/Info.plist"].fileSystemRepresentation;
    return path && getxattr(path, "io.github.rookie502.rookieclip.identity-proof",
                           proof, size, 0, XATTR_NOFOLLOW) == (ssize_t)size;
}

bool rc_identity_proof(uint8_t *proof, size_t size) {
    @autoreleasepool {
        return readProof(NSBundle.mainBundle.bundleURL, proof, size);
    }
}

static bool signingHash(SecStaticCodeRef code, NSBundle *ours, NSURL *expected, uint8_t *hash, size_t size) {
    CFDictionaryRef raw = NULL;
    if (SecCodeCopySigningInformation(code, kSecCSSigningInformation, &raw) != errSecSuccess ||
        !raw) return false;
    NSDictionary *info = CFBridgingRelease(raw);
    NSData *cdhash = info[(__bridge NSString *)kSecCodeInfoUnique];
    NSURL *executable = info[(__bridge NSString *)kSecCodeInfoMainExecutable];
    NSString *identifier = info[(__bridge NSString *)kSecCodeInfoIdentifier];
    NSString *expectedID = [ours objectForInfoDictionaryKey:@"RookieClipIdentityPeerID"];
    if (cdhash.length != size || ![identifier isEqualToString:expectedID] ||
        (expected && ![executable.URLByResolvingSymlinksInPath.path
            isEqualToString:expected.URLByResolvingSymlinksInPath.path])) return false;
    memcpy(hash, cdhash.bytes, size);
    return true;
}

bool rc_identity_launch_proof(bool bundled, uint8_t *hash, size_t hashSize, uint8_t *proof, size_t proofSize) {
    @autoreleasepool {
        NSBundle *ours = NSBundle.mainBundle;
        NSURL *url = peerURL(ours, bundled);
        if (!url || !readProof(url, proof, proofSize)) return false;
        NSURL *expected = [NSBundle bundleWithURL:url].executableURL;
        SecStaticCodeRef code = NULL;
        if (!expected || SecStaticCodeCreateWithPath((__bridge CFURLRef)url,
                kSecCSDefaultFlags, &code) != errSecSuccess) return false;
        bool trusted = SecStaticCodeCheckValidity(code, kSecCSStrictValidate, NULL) == errSecSuccess &&
            signingHash(code, ours, expected, hash, hashSize);
        CFRelease(code);
        return trusted;
    }
}

bool rc_identity_install(void) {
    @autoreleasepool {
        NSBundle *ours = NSBundle.mainBundle;
        NSURL *source = peerURL(ours, YES);
        NSURL *destination = peerURL(ours, NO);
        NSURL *parent = destination.URLByDeletingLastPathComponent;
        NSFileManager *files = NSFileManager.defaultManager;
        NSDictionary *privateMode = @{NSFilePosixPermissions: @(0700)};
        if (!source || !destination || ![files createDirectoryAtURL:parent
                withIntermediateDirectories:YES attributes:privateMode error:NULL]) return false;

        NSURL *stage = [parent URLByAppendingPathComponent:
            [@".identity-" stringByAppendingString:NSUUID.UUID.UUIDString]];
        if (![files createDirectoryAtURL:stage withIntermediateDirectories:NO
                              attributes:privateMode error:NULL]) return false;
        NSURL *copy = [stage URLByAppendingPathComponent:destination.lastPathComponent];
        bool installed = [files copyItemAtURL:source toURL:copy error:NULL] &&
            (renamex_np(copy.fileSystemRepresentation, destination.fileSystemRepresentation, RENAME_EXCL) == 0 ||
                errno == EEXIST);
        [files removeItemAtURL:stage error:NULL];
        return installed;
    }
}

bool rc_identity_peer(int socket, uint8_t *hash, size_t size) {
    @autoreleasepool {
        uid_t uid;
        gid_t gid;
        audit_token_t audit;
        socklen_t length = sizeof(audit);
        if (getpeereid(socket, &uid, &gid) || uid != geteuid() ||
            getsockopt(socket, SOL_LOCAL, LOCAL_PEERTOKEN, &audit, &length) ||
            length != sizeof(audit)) return false;
        NSBundle *ours = NSBundle.mainBundle;
        // A released desktop may move between Applications directories.
        // The desktop always pins the helper at its fixed user-data path.
        NSURL *expected = nil;
        if (!isHost(ours)) {
            NSURL *url = peerURL(ours, NO);
            expected = url ? [NSBundle bundleWithURL:url].executableURL : nil;
            if (!expected) return false;
        }
        NSDictionary *attributes = @{
            (__bridge NSString *)kSecGuestAttributeAudit: [NSData dataWithBytes:&audit length:sizeof(audit)],
        };
        SecCodeRef guest = NULL;
        if (SecCodeCopyGuestWithAttributes(NULL, (__bridge CFDictionaryRef)attributes,
                                          kSecCSDefaultFlags, &guest) != errSecSuccess) return false;
        SecStaticCodeRef installed = NULL;
        // Bind the live process to its on-disk code, then check the complete
        // signed bundle before accepting a release proof for that process.
        bool trusted = SecCodeCheckValidity(guest, kSecCSDefaultFlags, NULL) == errSecSuccess &&
            SecCodeCopyStaticCode(guest, kSecCSDefaultFlags, &installed) == errSecSuccess &&
            SecStaticCodeCheckValidity(installed, kSecCSStrictValidate | kSecCSCheckNestedCode,
                                       NULL) == errSecSuccess &&
            signingHash(installed, ours, expected, hash, size);
        if (installed) CFRelease(installed);
        CFRelease(guest);
        return trusted;
    }
}

// These are login keychain items using the legacy file-based ACL. Only the
// identity helper changes this process-wide option, on its serial request loop.
bool rc_identity_keychain_interaction(bool allowed) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    return SecKeychainSetUserInteractionAllowed(allowed) == errSecSuccess;
#pragma clang diagnostic pop
}

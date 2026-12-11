#include <stdint.h>
#include <sys/un.h>

// The socket carries only a frontmost application PID and a pasteboard change
// count. Local macOS arm64 and x86_64 processes both use little-endian integers.
enum { RCPasteProtocolVersion = 1 };
typedef struct {
    uint32_t version;
    int32_t targetPID;
    uint32_t pasteboardChange;
    uint32_t issuedAtMs;
} RCPasteRequest;

static inline NSString *rc_paste_socket_path(NSBundle *bundle) {
    NSString *name = [bundle objectForInfoDictionaryKey:@"RookieClipPasteSocket"];
    if (![name isKindOfClass:NSString.class] || name.length == 0 || name.length > 24) return nil;
    NSCharacterSet *allowed = [NSCharacterSet characterSetWithCharactersInString:
        @"abcdefghijklmnopqrstuvwxyz0123456789-"];
    if ([name rangeOfCharacterFromSet:allowed.invertedSet].location != NSNotFound) return nil;
    return [[NSTemporaryDirectory() stringByAppendingPathComponent:name]
            stringByAppendingPathComponent:@"paste"];
}

static inline NSURL *rc_sibling_app(NSBundle *bundle, NSString *key) {
    NSString *name = [bundle objectForInfoDictionaryKey:key];
    if (![name isKindOfClass:NSString.class] || ![name.pathExtension isEqualToString:@"app"] ||
        ![name.lastPathComponent isEqualToString:name]) return nil;
    return [bundle.bundleURL.URLByDeletingLastPathComponent
            URLByAppendingPathComponent:name isDirectory:YES];
}

// Linked only into the disposable desktop compiled by check-macos-updates.py.
// Deliver events through AppKit, never to an external process.
bool rc_trial_input(int32_t action) {
    if (action == 7) {
        dispatch_async(dispatch_get_main_queue(), ^{ [NSApp terminate:nil]; });
        return true;
    }
    NSString *front = NSWorkspace.sharedWorkspace.frontmostApplication.bundleIdentifier;
    if (action == 0) return [front isEqualToString:@"com.apple.TextEdit"];
    if (action == 1) return [front isEqualToString:@"com.apple.finder"];
    NSWindow *window = NSApp.keyWindow;
    if (!owns_keyboard(window)) return false;
    if (action == 2) {
        if (window != managerWindow) return false;
        dispatch_async(dispatch_get_main_queue(), ^{
            [[window standardWindowButton:NSWindowCloseButton] performClick:nil];
        });
        return true;
    }
    NSString *characters;
    unsigned short code;
    NSEventModifierFlags flags = 0;
    switch (action) {
        case 3: characters = @"w"; code = kVK_ANSI_W; flags = NSEventModifierFlagCommand; break;
        case 4: characters = @"\uF701"; code = kVK_DownArrow; flags = NSEventModifierFlagFunction; break;
        case 5: characters = @"\uF700"; code = kVK_UpArrow; flags = NSEventModifierFlagFunction; break;
        case 6: characters = @"\r"; code = kVK_Return; break;
        default: return false;
    }
    for (int down = 1; down >= 0; down--) {
        NSEvent *event = [NSEvent keyEventWithType:down ? NSEventTypeKeyDown : NSEventTypeKeyUp
            location:NSZeroPoint modifierFlags:flags timestamp:NSProcessInfo.processInfo.systemUptime
            windowNumber:window.windowNumber context:nil characters:characters
            charactersIgnoringModifiers:characters isARepeat:NO keyCode:code];
        [NSApp postEvent:event atStart:NO];
    }
    return true;
}

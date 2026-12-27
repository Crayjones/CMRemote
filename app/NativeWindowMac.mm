#import <AppKit/AppKit.h>
#include <Carbon/Carbon.h>
#include <QPointer>
#include <QWidget>
#include <functional>
#include <memory>
#include <objc/runtime.h>

// Non-ARC. AppKit orders a window hidden during its fullscreen exit animation
// back on screen when the animation ends; hide it again if Qt still has it hidden.
void rmNativeKeepHiddenAfterFullScreen(QWidget* widget) {
    if (!widget->testAttribute(Qt::WA_WState_Created)) return;
    NSWindow* window = reinterpret_cast<NSView*>(widget->winId()).window;
    if (!window) return;
    auto observer = std::make_shared<id>(nil);
    const auto remove = [observer] {
        if (!*observer) return;
        [[NSNotificationCenter defaultCenter] removeObserver:*observer]; [*observer release]; *observer = nil;
    };
    QPointer<QWidget> target = widget;
    *observer = [[[NSNotificationCenter defaultCenter] addObserverForName:NSWindowDidExitFullScreenNotification object:window
                                                                   queue:[NSOperationQueue mainQueue] usingBlock:^(NSNotification*) {
        if (target && !target->isVisible()) [window orderOut:nil];
        remove();
    }] retain];
    QObject::connect(widget, &QObject::destroyed, remove);
}

// Qt reports a requested minimize before AppKit has left fullscreen and moved
// the window to the Dock; this is true only once it is in the Dock.
bool rmNativeMiniaturized(QWidget* widget) {
    if (!widget->testAttribute(Qt::WA_WState_Created)) return false;
    NSWindow* window = reinterpret_cast<NSView*>(widget->winId()).window;
    return window && window.miniaturized;
}

// Qt minimizes a fullscreen window by leaving fullscreen first, but sometimes
// never takes the second step; take it once the window has left fullscreen.
void rmNativeFinishMinimize(QWidget* widget) {
    if (!widget->testAttribute(Qt::WA_WState_Created)) return;
    NSWindow* window = reinterpret_cast<NSView*>(widget->winId()).window;
    if (window && window.visible && !window.miniaturized && !(window.styleMask & NSWindowStyleMaskFullScreen)) [window miniaturize:nil];
}

// Quick Connect shares the title bar row: hide the title text and report where
// the window buttons end (x) and how tall the title bar is.
QSize rmNativeTitleBarInset(QWidget* widget) {
    NSWindow* window = reinterpret_cast<NSView*>(widget->winId()).window;
    if (!window) return {};
    window.titleVisibility = NSWindowTitleHidden;
    NSButton* zoom = [window standardWindowButton:NSWindowZoomButton];
    const int x = zoom ? int(NSMaxX(zoom.frame)) + 12 : 80;
    const int height = int(NSHeight(window.frame) - NSHeight(window.contentLayoutRect));
    return QSize(x, height > 0 ? height : 28);
}

// The current hardware keyboard is an ISO layout (Apple swaps two key codes on those).
bool rmNativeIsoKeyboard() { return KBGetLayoutType(LMGetKbdType()) == kKeyboardISO; }

namespace { bool controlClick = false; }
// Qt reports a Control-click as the right button. Record whether the latest mouse
// press was really a left press with Control held; a session view asks this.
void rmNativeTrackControlClick() {
    static bool installed = false;
    if (installed) return;
    installed = true;
    [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskLeftMouseDown | NSEventMaskRightMouseDown | NSEventMaskOtherMouseDown handler:^NSEvent*(NSEvent* event) {
        controlClick = event.type == NSEventTypeLeftMouseDown && (event.modifierFlags & NSEventModifierFlagControl);
        return event;
    }];
}
bool rmNativeControlClick() { return controlClick; }

namespace {
// Windows that may not become key while an activation lands on a fullscreen window.
NSHashTable<NSWindow*>* refusingKey() {
    static NSHashTable<NSWindow*>* windows = [[NSHashTable weakObjectsHashTable] retain];
    return windows;
}
// Qt's window classes decide canBecomeKeyWindow; wrap each class once so a
// window in refusingKey() declines.
void wrapCanBecomeKey(Class cls) {
    static NSMutableSet* wrapped = [[NSMutableSet alloc] init];
    if ([wrapped containsObject:cls]) return;
    [wrapped addObject:cls];
    const SEL selector = @selector(canBecomeKeyWindow);
    const Method method = class_getInstanceMethod(cls, selector);
    using Original = BOOL (*)(id, SEL);
    const auto original = reinterpret_cast<Original>(method_getImplementation(method));
    const IMP replacement = imp_implementationWithBlock(^BOOL(NSWindow* window) {
        return [refusingKey() containsObject:window] ? NO : original(window, selector);
    });
    // Defined on a superclass: add the override here; defined here: replace it.
    if (!class_addMethod(cls, selector, replacement, method_getTypeEncoding(method))) method_setImplementation(method, replacement);
}
// Each activation that refuses key gets a number, so an older timeout cannot end a newer one.
quint64 refusal = 0;
void stopRefusingKey() { ++refusal; [refusingKey() removeAllObjects]; }
}

// Activating the app (Cmd+Tab, a window switcher) when its last key window is
// fullscreen on another Space first makes a window on the current Space key,
// then switches to the fullscreen one: the main window briefly took focus and
// rose above the app the user left, and focus-ordered switchers listed it
// ahead of that app. While such an activation lands, only the fullscreen
// window may become key.
void rmNativeActivateFullscreenDirectly() {
    static bool installed = false;
    if (installed) return;
    installed = true;
    static NSInteger lastKey = 0;
    NSNotificationCenter* center = [NSNotificationCenter defaultCenter];
    [center addObserverForName:NSWindowDidResignKeyNotification object:nil queue:nil usingBlock:^(NSNotification* note) {
        lastKey = static_cast<NSWindow*>(note.object).windowNumber;
    }];
    [center addObserverForName:NSApplicationWillBecomeActiveNotification object:NSApp queue:nil usingBlock:^(NSNotification*) {
        NSWindow* target = [NSApp windowWithWindowNumber:lastKey];
        // A click activates the window under the pointer; leave that alone.
        if (!target || !target.visible || target.miniaturized || !(target.styleMask & NSWindowStyleMaskFullScreen) || target.onActiveSpace
            || NSEvent.pressedMouseButtons) return;
        stopRefusingKey(); const quint64 current = refusal;
        for (NSWindow* window in NSApp.windows) {
            if (window == target || window.parentWindow == target || window.sheetParent == target || !window.visible) continue;
            wrapCanBecomeKey(object_getClass(window)); [refusingKey() addObject:window];
        }
        // The fullscreen window normally takes key well within this.
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 1500 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{ if (refusal == current) stopRefusingKey(); });
    }];
    [center addObserverForName:NSWindowDidBecomeKeyNotification object:nil queue:nil usingBlock:^(NSNotification*) { stopRefusingKey(); }];
    [center addObserverForName:NSApplicationDidResignActiveNotification object:NSApp queue:nil usingBlock:^(NSNotification*) { stopRefusingKey(); }];
}

// Hides a window without leaving this Space: AppKit otherwise hands key to the
// app's next window, and switches Spaces when that one is a fullscreen session.
void rmNativeHideOnThisSpace(QWidget* widget) {
    NSWindow* hiding = reinterpret_cast<NSView*>(widget->winId()).window;
    stopRefusingKey(); const quint64 current = refusal;
    for (NSWindow* window in NSApp.windows) {
        if (window == hiding || !window.visible || window.onActiveSpace) continue;
        wrapCanBecomeKey(object_getClass(window)); [refusingKey() addObject:window];
    }
    widget->hide();
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 500 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{ if (refusal == current) stopRefusingKey(); });
}

// Clicking the Dock icon, or opening the app again while it runs. The handler
// returns true when it showed a window, so AppKit need not restore another.
void rmNativeOnReopen(std::function<bool()> handler) {
    static std::function<bool()> reopen;
    reopen = std::move(handler);
    static bool installed = false;
    if (installed) return;
    installed = true;
    const SEL selector = @selector(applicationShouldHandleReopen:hasVisibleWindows:);
    const Class cls = object_getClass(NSApp.delegate);
    const Method method = class_getInstanceMethod(cls, selector);
    using Original = BOOL (*)(id, SEL, NSApplication*, BOOL);
    const auto original = method ? reinterpret_cast<Original>(method_getImplementation(method)) : nullptr;
    const IMP replacement = imp_implementationWithBlock(^BOOL(id delegate, NSApplication* app, BOOL visible) {
        const BOOL result = original ? original(delegate, selector, app, visible) : YES;
        return reopen && reopen() ? NO : result;
    });
    const char* types = method ? method_getTypeEncoding(method) : "B@:@B";
    if (!class_addMethod(cls, selector, replacement, types)) method_setImplementation(method, replacement);
}

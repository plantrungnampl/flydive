#import <AppKit/AppKit.h>
#include <stdbool.h>

// The answer label: a drawn face, real text over it and two buttons. All calls
// run on the main thread. Rectangles are points from the top-left corner.
enum { DDAnswerCopy = 1, DDAnswerClose };
typedef void (*DDAnswer)(const void *, unsigned);

static NSString *string(const char *bytes, NSUInteger length) {
    return [[NSString alloc] initWithBytes:bytes length:length encoding:NSUTF8StringEncoding] ?: @"";
}

// The same size and ink as the rest of the HUD.
static NSAttributedString *styled(NSString *text) {
    return [[NSAttributedString alloc] initWithString:text attributes:@{
        NSFontAttributeName : [NSFont systemFontOfSize:14],
        NSForegroundColorAttributeName :
            [NSColor colorWithSRGBRed:244 / 255. green:241 / 255. blue:234 / 255. alpha:1],
    }];
}

// Measuring and display share one layout engine, so lines break alike.
static NSTextContainer *container(NSTextStorage *storage, CGFloat width) {
    NSLayoutManager *layout = [NSLayoutManager new];
    [storage addLayoutManager:layout];
    NSTextContainer *box = [[NSTextContainer alloc] initWithSize:NSMakeSize(width, CGFLOAT_MAX)];
    box.lineFragmentPadding = 0;
    [layout addTextContainer:box];
    return box;
}

@interface FlyDiveAnswerText : NSTextView
@end

@implementation FlyDiveAnswerText
- (BOOL)acceptsFirstMouse:(NSEvent *)event { return YES; }
- (BOOL)needsPanelToBecomeKey { return YES; }

- (void)mouseDown:(NSEvent *)event {
    // The panel does not activate FlyDive, but needs the keyboard for Cmd+C.
    [self.window makeKeyWindow];
    [self.window makeFirstResponder:self];
    [super mouseDown:event];
}

- (BOOL)performKeyEquivalent:(NSEvent *)event {
    // FlyDive has no Edit menu to carry these shortcuts.
    NSEventModifierFlags held = event.modifierFlags &
        (NSEventModifierFlagCommand | NSEventModifierFlagShift |
         NSEventModifierFlagOption | NSEventModifierFlagControl);
    if (held == NSEventModifierFlagCommand && self.window.firstResponder == self) {
        NSString *key = event.charactersIgnoringModifiers.lowercaseString;
        if ([key isEqualToString:@"c"]) {
            [self copy:nil];
            return YES;
        }
        if ([key isEqualToString:@"a"]) {
            [self selectAll:nil];
            return YES;
        }
    }
    return [super performKeyEquivalent:event];
}
@end

@interface FlyDiveAnswerView : NSView {
@public
    const void *context;
    DDAnswer send;
    NSTextStorage *storage;
    FlyDiveAnswerText *text;
    NSRect copyButton, closeButton;
    unsigned pressed;
}
@end

@implementation FlyDiveAnswerView
- (BOOL)isFlipped { return YES; }
- (BOOL)acceptsFirstMouse:(NSEvent *)event { return YES; }

- (NSView *)hitTest:(NSPoint)point {
    NSPoint local = [self convertPoint:point fromView:self.superview];
    if (!NSPointInRect(local, self.bounds)) return nil;
    return NSPointInRect(local, text.frame) ? text : self;
}

- (unsigned)buttonAt:(NSEvent *)event {
    NSPoint local = [self convertPoint:event.locationInWindow fromView:nil];
    if (NSPointInRect(local, closeButton)) return DDAnswerClose;
    if (NSPointInRect(local, copyButton)) return DDAnswerCopy;
    return 0;
}

- (void)mouseDown:(NSEvent *)event { pressed = [self buttonAt:event]; }

- (void)mouseUp:(NSEvent *)event {
    unsigned button = pressed;
    pressed = 0;
    if (button && button == [self buttonAt:event]) send(context, button);
}
@end

void flydive_answer_install(NSWindow *window, const void *context, DDAnswer send) {
    FlyDiveAnswerView *view = [[FlyDiveAnswerView alloc] initWithFrame:window.contentView.bounds];
    view->context = context;
    view->send = send;
    view->storage = [NSTextStorage new];
    FlyDiveAnswerText *text = [[FlyDiveAnswerText alloc] initWithFrame:NSMakeRect(0, 0, 1, 1)
                                                        textContainer:container(view->storage, 1)];
    text.editable = NO;
    text.selectable = YES;
    text.drawsBackground = NO;
    // The ink is always light, so selections need the dark highlight colors.
    text.appearance = [NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
    text.textContainerInset = NSZeroSize;
    text.verticallyResizable = NO;
    text.horizontallyResizable = NO;
    text.textContainer.widthTracksTextView = YES;
    view->text = text;
    window.contentView = view;
}

void flydive_answer_measure(const char *bytes, NSUInteger length, double width,
                            double *used_width, double *used_height) {
    NSTextStorage *storage =
        [[NSTextStorage alloc] initWithAttributedString:styled(string(bytes, length))];
    NSTextContainer *box = container(storage, width);
    [box.layoutManager ensureLayoutForTextContainer:box];
    NSRect used = [box.layoutManager usedRectForTextContainer:box];
    *used_width = NSMaxX(used);
    *used_height = NSMaxY(used);
}

void flydive_answer_set(NSWindow *window, NSView *face, const char *bytes, NSUInteger length,
                        NSRect body, NSRect copy, NSRect close) {
    FlyDiveAnswerView *view = (FlyDiveAnswerView *)window.contentView;
    NSString *text = string(bytes, length);
    // Setting equal text again would drop the selection.
    if (![view->storage.string isEqualToString:text])
        [view->storage setAttributedString:styled(text)];
    view->text.frame = body;
    view->copyButton = copy;
    view->closeButton = close;
    view.subviews = @[ face, view->text ];
}

bool flydive_answer_copy(const char *bytes, NSUInteger length) {
    NSPasteboard *board = NSPasteboard.generalPasteboard;
    [board clearContents];
    return [board setString:string(bytes, length) forType:NSPasteboardTypeString];
}

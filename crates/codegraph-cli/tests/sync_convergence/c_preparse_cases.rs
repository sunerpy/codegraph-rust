//! The C and Objective-C cases of the plan's PR-CEXT1: text the pre-parse
//! rewrites at the same offsets (a macro alone on its line, a damaged `#if`
//! group, a macro written before a block, `NS_ENUM`), edited in both
//! directions, and a superclass read from the `@interface` line of a class
//! an attribute macro opens. `cases.rs` re-exports them, so `main.rs`
//! registers them in its `matrix!` list like the rest.

use codegraph_core::types::Language;

use crate::{Case, Change};

const GLIB_MAIN_C: &str = "#include \"glib.h\"\n\nint main(void) {\n    return g_size();\n}\n";

const GLIB_H_PLAIN: &str = "#include <glib/gtypes.h>\n\n\ntypedef struct _GBytes GBytes;\nint g_size(void) {\n    return 1;\n}\n";

const GLIB_H_BEGIN_DECLS: &str = "#include <glib/gtypes.h>\n\nG_BEGIN_DECLS\ntypedef struct _GBytes GBytes;\nint g_size(void) {\n    return 1;\n}\n";

/// `G_BEGIN_DECLS` is written below an `#include <…>`, in place of a blank
/// line: the typedef below it stays indexed.
pub fn c_lone_macro_line_added_below_an_include() -> Case {
    Case::new(Change::BodyEdit, &[Language::C])
        .file("glib.h", GLIB_H_PLAIN)
        .file("main.c", GLIB_MAIN_C)
        .write("glib.h", GLIB_H_BEGIN_DECLS)
        .named_before("type_alias", "GBytes")
        .named_after("type_alias", "GBytes")
        .edge_throughout("function main", "calls", "function g_size")
}

/// The same macro line goes again.
pub fn c_lone_macro_line_removed_below_an_include() -> Case {
    Case::new(Change::BodyEdit, &[Language::C])
        .file("glib.h", GLIB_H_BEGIN_DECLS)
        .file("main.c", GLIB_MAIN_C)
        .write("glib.h", GLIB_H_PLAIN)
        .named_before("type_alias", "GBytes")
        .named_after("type_alias", "GBytes")
        .edge_throughout("function main", "calls", "function g_size")
}

const METER_VIRTUAL_C: &str = "int virtualRead(int id) {\n    return id;\n}\n";

const METER_PLAIN: &str = "int virtualRead(int id);\n\nvoid currentMeterRead(int id)\n{\n    if (id == 1) {\n        adcRead(id);\n    }\n\n    else if (id == 2) {\n        virtualRead(id);\n    }\n\n    else {\n        resetMeter(id);\n    }\n}\n";

const METER_DAMAGED: &str = "int virtualRead(int id);\n\nvoid currentMeterRead(int id)\n{\n    if (id == 1) {\n        adcRead(id);\n    }\n#ifdef USE_VIRTUAL\n    else if (id == 2) {\n        virtualRead(id);\n    }\n#endif\n    else {\n        resetMeter(id);\n    }\n}\n";

/// An `else if` arm of a function's chain comes to sit behind `#ifdef`: the
/// group is opened, and its call stays the function's.
pub fn c_if_group_opens_around_an_else_arm() -> Case {
    Case::new(Change::BodyEdit, &[Language::C])
        .file("virtual.c", METER_VIRTUAL_C)
        .file("meter.c", METER_PLAIN)
        .write("meter.c", METER_DAMAGED)
        .edge_throughout("function currentMeterRead", "calls", "function virtualRead")
        .unnamed_after("function", "if")
}

/// The `#ifdef` around the arm goes again.
pub fn c_if_group_around_an_else_arm_goes() -> Case {
    Case::new(Change::BodyEdit, &[Language::C])
        .file("virtual.c", METER_VIRTUAL_C)
        .file("meter.c", METER_DAMAGED)
        .write("meter.c", METER_PLAIN)
        .edge_throughout("function currentMeterRead", "calls", "function virtualRead")
        .unnamed_before("function", "if")
}

/// A body edit inside a block macro written in capitals and an iterator
/// macro: the calls stay the function's.
pub fn c_statement_macro_block_body_edit() -> Case {
    Case::new(Change::BodyEdit, &[Language::C])
        .file(
            "busy.c",
            "int one(void) { return 1; }\nint two(void) { return 2; }\n\nstatic int markBusy(int *list)\n{\n    ATOMIC_BLOCK(NVIC_PRIO_MAX) {\n        one();\n    }\n    list_for_each(list) {\n        one();\n    }\n    return 0;\n}\n",
        )
        .write(
            "busy.c",
            "int one(void) { return 1; }\nint two(void) { return 2; }\n\nstatic int markBusy(int *list)\n{\n    ATOMIC_BLOCK(NVIC_PRIO_MAX) {\n        two();\n    }\n    list_for_each(list) {\n        two();\n    }\n    return 0;\n}\n",
        )
        .edge_before("function markBusy", "calls", "function one")
        .edge_after("function markBusy", "calls", "function two")
        .no_edge_after("function markBusy", "calls", "function one")
}

const GREETER_H: &str = "#import <Foundation/Foundation.h>\n\nNS_ASSUME_NONNULL_BEGIN\n\n@protocol Greeting\n- (NSString *)greet:(NSString *)name;\n@end\n\n@interface Greeter : NSObject <Greeting>\n@end\n\nNS_ASSUME_NONNULL_END\n";

const GREETER_H_PLAIN: &str = "#import <Foundation/Foundation.h>\n\n\n\n@protocol Greeting\n- (NSString *)greet:(NSString *)name;\n@end\n\n@interface Greeter : NSObject <Greeting>\n@end\n\n\n";

const GREETER_M: &str = "#import \"Greeter.h\"\n\n@implementation Greeter\n- (NSString *)greet:(NSString *)name {\n    return name;\n}\n@end\n";

/// A method body of a class whose header opens with
/// `NS_ASSUME_NONNULL_BEGIN` changes: the header's protocol and class stay.
pub fn objc_lone_macro_header_body_edit() -> Case {
    Case::new(Change::BodyEdit, &[Language::ObjC])
        .file("Greeter.h", GREETER_H)
        .file("Greeter.m", GREETER_M)
        .write(
            "Greeter.m",
            "#import \"Greeter.h\"\n\n@implementation Greeter\n- (NSString *)greet:(NSString *)name {\n    return [name copy];\n}\n@end\n",
        )
        .edge_throughout("class Greeter @Greeter.h", "implements", "protocol Greeting")
}

/// `NS_ASSUME_NONNULL_BEGIN` and `NS_ASSUME_NONNULL_END` are written in
/// place of blank lines around a header's declarations.
pub fn objc_lone_macro_lines_added_around_a_header() -> Case {
    Case::new(Change::BodyEdit, &[Language::ObjC])
        .file("Greeter.h", GREETER_H_PLAIN)
        .file("Greeter.m", GREETER_M)
        .write("Greeter.h", GREETER_H)
        .edge_throughout(
            "class Greeter @Greeter.h",
            "implements",
            "protocol Greeting",
        )
}

/// The same macro lines go again.
pub fn objc_lone_macro_lines_removed_around_a_header() -> Case {
    Case::new(Change::BodyEdit, &[Language::ObjC])
        .file("Greeter.h", GREETER_H)
        .file("Greeter.m", GREETER_M)
        .write("Greeter.h", GREETER_H_PLAIN)
        .edge_throughout(
            "class Greeter @Greeter.h",
            "implements",
            "protocol Greeting",
        )
}

/// An `NS_ENUM` is renamed in its header.
pub fn objc_ns_enum_renamed() -> Case {
    Case::new(Change::RenameSymbol, &[Language::ObjC])
        .file(
            "Cache.h",
            "#import <Foundation/Foundation.h>\n\ntypedef NS_ENUM(NSInteger, CacheType) {\n    CacheTypeNone,\n    CacheTypeDisk,\n};\n\n@interface Cache : NSObject\n@end\n",
        )
        .write(
            "Cache.h",
            "#import <Foundation/Foundation.h>\n\ntypedef NS_ENUM(NSInteger, ImageCacheType) {\n    CacheTypeNone,\n    CacheTypeDisk,\n};\n\n@interface Cache : NSObject\n@end\n",
        )
        .named_before("enum", "CacheType")
        .named_after("enum", "ImageCacheType")
        .unnamed_after("enum", "CacheType")
        .named_after("enum_member", "CacheTypeDisk")
}

const SWIFT_NAMED_H: &str = "#import <Foundation/Foundation.h>\n#import \"Base.h\"\n#import \"Other.h\"\n\nNS_SWIFT_NAME(Standard)\n@interface Std : Base\n@end\n";

/// A class an attribute macro opens takes another superclass: its message
/// to `super` follows, read from the `@interface` line.
pub fn objc_super_send_follows_the_superclass_of_a_class_an_attribute_macro_opens() -> Case {
    Case::new(Change::EditHeritage, &[Language::ObjC])
        .file(
            "Base.h",
            "#import <Foundation/Foundation.h>\n\n@interface Base : NSObject\n- (BOOL)validate;\n@end\n",
        )
        .file(
            "Base.m",
            "#import \"Base.h\"\n\n@implementation Base\n- (BOOL)validate {\n    return YES;\n}\n@end\n",
        )
        .file(
            "Other.h",
            "#import <Foundation/Foundation.h>\n\n@interface Other : NSObject\n- (BOOL)validate;\n@end\n",
        )
        .file(
            "Other.m",
            "#import \"Other.h\"\n\n@implementation Other\n- (BOOL)validate {\n    return NO;\n}\n@end\n",
        )
        .file("Std.h", SWIFT_NAMED_H)
        .file(
            "Std.m",
            "#import \"Std.h\"\n\n@implementation Std\n- (BOOL)validate {\n    return [super validate];\n}\n@end\n",
        )
        .write(
            "Std.h",
            "#import <Foundation/Foundation.h>\n#import \"Base.h\"\n#import \"Other.h\"\n\nNS_SWIFT_NAME(Standard)\n@interface Std : Other\n@end\n",
        )
        .edge_before("method Std::validate", "calls", "method Base::validate")
        .edge_after("method Std::validate", "calls", "method Other::validate")
        .no_edge_after("method Std::validate", "calls", "method Base::validate")
}

/// A class an attribute macro opens comes to derive from the class that
/// declares the method its message to `super` names, where before its
/// superclass had none: the message, unresolved before, reaches it. The
/// change shows only in the Objective-C head row, which reads the
/// `@interface` line too.
pub fn objc_super_send_reaches_a_method_once_a_class_an_attribute_macro_opens_derives_its_owner()
-> Case {
    Case::new(Change::EditHeritage, &[Language::ObjC])
        .file(
            "Base.h",
            "#import <Foundation/Foundation.h>\n\n@interface Base : NSObject\n- (BOOL)check;\n@end\n",
        )
        .file(
            "Base.m",
            "#import \"Base.h\"\n\n@implementation Base\n- (BOOL)check {\n    return YES;\n}\n@end\n",
        )
        .file(
            "Plain.h",
            "#import <Foundation/Foundation.h>\n\n@interface Plain : NSObject\n@end\n",
        )
        .file(
            "Std.h",
            "#import <Foundation/Foundation.h>\n#import \"Base.h\"\n#import \"Plain.h\"\n\nNS_SWIFT_NAME(Standard)\n@interface Std : Plain\n@end\n",
        )
        .file(
            "Std.m",
            "#import \"Std.h\"\n\n@implementation Std\n- (BOOL)validate {\n    return [super check];\n}\n@end\n",
        )
        .write(
            "Std.h",
            "#import <Foundation/Foundation.h>\n#import \"Base.h\"\n#import \"Plain.h\"\n\nNS_SWIFT_NAME(Standard)\n@interface Std : Base\n@end\n",
        )
        .no_edge_before("method Std::validate", "calls", "method Base::check")
        .edge_after("method Std::validate", "calls", "method Base::check")
}

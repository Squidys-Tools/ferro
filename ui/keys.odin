package ferro_ui

// Neutral virtual-key codes, deliberately identical to the Windows VK values: every widget and shortcut is
// written against them, and each platform translates its own key events into these. macOS hardware keyCodes
// map in main_darwin.odin (Cmd-for-Ctrl); the control API speaks them natively because `ferro ui key` was
// born on Windows.

VK_BACK    :: u32(0x08)
VK_TAB     :: u32(0x09)
VK_RETURN  :: u32(0x0D)
VK_SHIFT   :: u32(0x10)
VK_CONTROL :: u32(0x11)
VK_ESCAPE  :: u32(0x1B)
VK_SPACE   :: u32(0x20)
VK_LEFT    :: u32(0x25)
VK_UP      :: u32(0x26)
VK_RIGHT   :: u32(0x27)
VK_DOWN    :: u32(0x28)
VK_LSHIFT  :: u32(0xA0)
VK_RSHIFT  :: u32(0xA1)
VK_LCONTROL :: u32(0xA2)
VK_RCONTROL :: u32(0xA3)
VK_F5      :: u32(0x74)

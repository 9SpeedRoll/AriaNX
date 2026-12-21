// Physical key order and VK codes from KeyboardView::sendChanges. Keep
// visual legends separate from the virtual keys delivered to the host.
macro_rules! key_table {
    ($( $key:ident = $code:literal => $legend:expr ),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(u8)]
        pub enum Key { $( $key = $code, )+ }
        impl Key {
            pub const ALL: [Self;82] = [$( Self::$key, )+];
            pub fn code(self)->u8{self as u8}
            pub(crate) fn english(self)->[&'static str;3]{
                match self { $( Self::$key => $legend, )+ }
            }
        }
    }
}

key_table! {
Backspace = 0x08 => ["Remove","Remove",""],
Escape = 0x1B => ["Esc","Esc",""],
Digit0 = 0x30 => ["0",")",""],
Digit1 = 0x31 => ["1","!",""],
Digit2 = 0x32 => ["2","@",""],
Digit3 = 0x33 => ["3","#",""],
Digit4 = 0x34 => ["4","$",""],
Digit5 = 0x35 => ["5","%",""],
Digit6 = 0x36 => ["6","^",""],
Digit7 = 0x37 => ["7","&",""],
Digit8 = 0x38 => ["8","*",""],
Digit9 = 0x39 => ["9","(",""],
A = 0x41 => ["a","A",""],
B = 0x42 => ["b","B",""],
C = 0x43 => ["c","C",""],
D = 0x44 => ["d","D",""],
E = 0x45 => ["e","E",""],
F = 0x46 => ["f","F",""],
G = 0x47 => ["g","G",""],
H = 0x48 => ["h","H",""],
I = 0x49 => ["i","I",""],
J = 0x4A => ["j","J",""],
K = 0x4B => ["k","K",""],
L = 0x4C => ["l","L",""],
M = 0x4D => ["m","M",""],
N = 0x4E => ["n","N",""],
O = 0x4F => ["o","O",""],
P = 0x50 => ["p","P",""],
Q = 0x51 => ["q","Q",""],
R = 0x52 => ["r","R",""],
S = 0x53 => ["s","S",""],
T = 0x54 => ["t","T",""],
U = 0x55 => ["u","U",""],
V = 0x56 => ["v","V",""],
W = 0x57 => ["w","W",""],
X = 0x58 => ["x","X",""],
Y = 0x59 => ["y","Y",""],
Z = 0x5A => ["z","Z",""],
Enter = 0x0D => ["Return","Return",""],
Space = 0x20 => ["Space","Space",""],
RightCtrl = 0xA3 => ["Ctrl","Ctrl",""],
AltGr = 0xA5 => ["Alt","Alt",""],
RightShift = 0xA1 => ["Shift","Shift",""],
Win = 0x5B => ["Win","Win",""],
Period = 0xBE => [".",">",""],
Comma = 0xBC => [",","<",""],
F1 = 0x70 => ["F1","F1",""],
F2 = 0x71 => ["F2","F2",""],
F3 = 0x72 => ["F3","F3",""],
F4 = 0x73 => ["F4","F4",""],
F5 = 0x74 => ["F5","F5",""],
F6 = 0x75 => ["F6","F6",""],
F7 = 0x76 => ["F7","F7",""],
F8 = 0x77 => ["F8","F8",""],
F9 = 0x78 => ["F9","F9",""],
F10 = 0x79 => ["F10","F10",""],
F11 = 0x7A => ["F11","F11",""],
F12 = 0x7B => ["F12","F12",""],
Tab = 0x09 => ["Tab","Tab",""],
Home = 0x24 => ["Home","Home",""],
End = 0x23 => ["End","End",""],
PageUp = 0x21 => ["PgUp","PgUp",""],
PageDown = 0x22 => ["PgDn","PgDn",""],
Delete = 0x2E => ["Delete","Delete",""],
Oem1 = 0xBA => [";",":",""],
Oem2 = 0xBF => ["/","?",""],
Oem3 = 0xC0 => ["`","~",""],
Oem4 = 0xDB => ["[","{",""],
Oem5 = 0xDC => ["\\","|",""],
Oem6 = 0xDD => ["]","}",""],
Oem7 = 0xDE => ["'","\"",""],
Minus = 0xBD => ["-","_",""],
Plus = 0xBB => ["=","+",""],
Down = 0x28 => ["↓","↓",""],
Left = 0x25 => ["←","←",""],
Right = 0x27 => ["→","→",""],
Up = 0x26 => ["↑","↑",""],
CapsLock = 0x14 => ["CapsLock","CapsLock",""],
Iso = 0xE2 => ["<",">",""],
LeftAlt = 0xA4 => ["Alt","Alt",""],
LeftCtrl = 0xA2 => ["Ctrl","Ctrl",""],
LeftShift = 0xA0 => ["Shift","Shift",""],
}

impl Key {
    pub fn is_modifier(self) -> bool {
        use Key::*;
        matches!(
            self,
            RightCtrl | LeftCtrl | RightShift | LeftShift | LeftAlt | AltGr | Win
        )
    }
}

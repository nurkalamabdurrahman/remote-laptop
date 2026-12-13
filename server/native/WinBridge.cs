using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.IO;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;
using System.Windows.Forms;

namespace WinBridge
{
    internal static class NativeMethods
    {
        public const int INPUT_MOUSE = 0;
        public const int INPUT_KEYBOARD = 1;

        public const uint MOUSEEVENTF_MOVE = 0x0001;
        public const uint MOUSEEVENTF_LEFTDOWN = 0x0002;
        public const uint MOUSEEVENTF_LEFTUP = 0x0004;
        public const uint MOUSEEVENTF_RIGHTDOWN = 0x0008;
        public const uint MOUSEEVENTF_RIGHTUP = 0x0010;
        public const uint MOUSEEVENTF_MIDDLEDOWN = 0x0020;
        public const uint MOUSEEVENTF_MIDDLEUP = 0x0040;
        public const uint MOUSEEVENTF_WHEEL = 0x0800;
        public const uint MOUSEEVENTF_HWHEEL = 0x01000;
        public const uint MOUSEEVENTF_ABSOLUTE = 0x8000;

        public const uint KEYEVENTF_EXTENDEDKEY = 0x0001;
        public const uint KEYEVENTF_KEYUP = 0x0002;
        public const uint KEYEVENTF_UNICODE = 0x0004;

        public const int SW_HIDE = 0;
        public const int SW_SHOWNORMAL = 1;
        public const int SW_SHOWMINIMIZED = 2;
        public const int SW_SHOWMAXIMIZED = 3;
        public const int SW_RESTORE = 9;

        public const uint WM_CLOSE = 0x0010;

        [StructLayout(LayoutKind.Sequential)]
        public struct INPUT
        {
            public int type;
            public InputUnion u;
        }

        [StructLayout(LayoutKind.Explicit)]
        public struct InputUnion
        {
            [FieldOffset(0)]
            public MOUSEINPUT mi;
            [FieldOffset(0)]
            public KEYBDINPUT ki;
            [FieldOffset(0)]
            public HARDWAREINPUT hi;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct MOUSEINPUT
        {
            public int dx;
            public int dy;
            public uint mouseData;
            public uint dwFlags;
            public uint time;
            public IntPtr dwExtraInfo;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct KEYBDINPUT
        {
            public ushort wVk;
            public ushort wScan;
            public uint dwFlags;
            public uint time;
            public IntPtr dwExtraInfo;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct HARDWAREINPUT
        {
            public uint uMsg;
            public ushort wParamL;
            public ushort wParamH;
        }

        public const int CURSOR_SHOWING = 0x00000001;
        public const uint DI_NORMAL = 0x0003;

        [StructLayout(LayoutKind.Sequential)]
        public struct POINT
        {
            public int X;
            public int Y;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct CURSORINFO
        {
            public int cbSize;
            public int flags;
            public IntPtr hCursor;
            public POINT ptScreenPos;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct ICONINFO
        {
            public bool fIcon;
            public int xHotspot;
            public int yHotspot;
            public IntPtr hbmMask;
            public IntPtr hbmColor;
        }

        public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

        [DllImport("user32.dll")]
        public static extern bool SetProcessDPIAware();

        [DllImport("user32.dll", SetLastError = true)]
        public static extern uint SendInput(uint nInputs, INPUT[] pInputs, int cbSize);

        [DllImport("user32.dll")]
        public static extern bool GetCursorPos(out POINT lpPoint);

        [DllImport("user32.dll")]
        public static extern bool SetCursorPos(int X, int Y);

        [DllImport("user32.dll")]
        public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);

        [DllImport("user32.dll")]
        public static extern bool IsWindowVisible(IntPtr hWnd);

        [DllImport("user32.dll")]
        public static extern bool IsIconic(IntPtr hWnd);

        [DllImport("user32.dll")]
        public static extern bool IsZoomed(IntPtr hWnd);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        public static extern int GetWindowText(IntPtr hWnd, StringBuilder lpString, int nMaxCount);

        [DllImport("user32.dll")]
        public static extern int GetWindowTextLength(IntPtr hWnd);

        [DllImport("user32.dll")]
        public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

        [DllImport("user32.dll")]
        public static extern IntPtr GetForegroundWindow();

        [DllImport("user32.dll")]
        public static extern bool SetForegroundWindow(IntPtr hWnd);

        [DllImport("user32.dll")]
        public static extern bool BringWindowToTop(IntPtr hWnd);

        [DllImport("user32.dll")]
        public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);

        [DllImport("user32.dll")]
        public static extern bool AttachThreadInput(uint idAttach, uint idAttachTo, bool fAttach);

        [DllImport("kernel32.dll")]
        public static extern uint GetCurrentThreadId();

        [DllImport("user32.dll", CharSet = CharSet.Auto)]
        public static extern IntPtr PostMessage(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);

        [DllImport("user32.dll")]
        public static extern bool LockWorkStation();

        [DllImport("user32.dll")]
        public static extern short VkKeyScan(char ch);

        [DllImport("user32.dll")]
        public static extern bool GetCursorInfo(out CURSORINFO pci);

        [DllImport("user32.dll")]
        public static extern bool GetIconInfo(IntPtr hIcon, out ICONINFO piconinfo);

        [DllImport("user32.dll", SetLastError = true)]
        public static extern bool DrawIconEx(
            IntPtr hdc,
            int xLeft,
            int yTop,
            IntPtr hIcon,
            int cxWidth,
            int cyWidth,
            int istepIfAniCur,
            IntPtr hbrFlickerFreeDraw,
            uint diFlags);

        [DllImport("gdi32.dll")]
        public static extern bool DeleteObject(IntPtr hObject);
    }

    internal static class Program
    {
        private static readonly JavaScriptSerializer Json = new JavaScriptSerializer { MaxJsonLength = 32 * 1024 * 1024 };
        private static readonly Dictionary<string, ushort> KeyMap = BuildKeyMap();
        private static readonly HashSet<ushort> ExtendedKeys = new HashSet<ushort>
        {
            0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28,
            0x2D, 0x2E, 0x5B, 0x5C, 0x5D, 0xA3, 0xA5
        };

        private static Bitmap _rawBmp;
        private static Graphics _rawGfx;
        private static int _rawW;
        private static int _rawH;

        private static Bitmap _scaledBmp;
        private static Graphics _scaledGfx;
        private static int _scaledW;
        private static int _scaledH;

        private static ImageCodecInfo _cachedJpegCodec;
        private static readonly MemoryStream _frameStream = new MemoryStream(128 * 1024);
        private static ulong _lastFrameSig;
        private static int _lastCursorX = -1;
        private static int _lastCursorY = -1;
        private static int _lastQuality = -1;
        private static int _lastMaxW = -1;

        private static bool IsRunningAsAdmin()
        {
            try
            {
                using (var identity = WindowsIdentity.GetCurrent())
                {
                    var principal = new WindowsPrincipal(identity);
                    return principal.IsInRole(WindowsBuiltInRole.Administrator);
                }
            }
            catch
            {
                return false;
            }
        }

        [STAThread]
        private static void Main()
        {
            Console.InputEncoding = Encoding.UTF8;
            Console.OutputEncoding = new UTF8Encoding(false);
            try { NativeMethods.SetProcessDPIAware(); } catch { }

            string line;
            while ((line = Console.ReadLine()) != null)
            {
                if (string.IsNullOrWhiteSpace(line)) continue;
                string id = null;
                try
                {
                    var req = Json.Deserialize<Dictionary<string, object>>(line);
                    id = req.ContainsKey("id") && req["id"] != null ? req["id"].ToString() : null;
                    string cmd = req.ContainsKey("cmd") && req["cmd"] != null ? req["cmd"].ToString() : "";
                    object data = Dispatch(cmd, req);
                    WriteResponse(id, true, data, null);
                }
                catch (Exception ex)
                {
                    WriteResponse(id, false, null, ex.Message);
                }
            }
        }

        private static void WriteResponse(string id, bool ok, object data, string error)
        {
            var payload = new Dictionary<string, object>
            {
                { "id", id },
                { "ok", ok }
            };
            if (ok) payload["data"] = data;
            else payload["error"] = error ?? "Unknown error";

            Console.WriteLine(Json.Serialize(payload));
            Console.Out.Flush();
        }

        private static int GetInt(Dictionary<string, object> req, string key, int def = 0)
        {
            if (!req.ContainsKey(key) || req[key] == null) return def;
            return Convert.ToInt32(req[key]);
        }

        private static double GetDouble(Dictionary<string, object> req, string key, double def = 0)
        {
            if (!req.ContainsKey(key) || req[key] == null) return def;
            return Convert.ToDouble(req[key]);
        }

        private static string GetString(Dictionary<string, object> req, string key, string def = "")
        {
            if (!req.ContainsKey(key) || req[key] == null) return def;
            return req[key].ToString();
        }

        private static object Dispatch(string cmd, Dictionary<string, object> req)
        {
            switch (cmd)
            {
                case "ping":
                    return new Dictionary<string, object>
                    {
                        { "pong", true },
                        { "isAdmin", IsRunningAsAdmin() }
                    };

                case "screen_info":
                {
                    Rectangle bounds = Screen.PrimaryScreen.Bounds;
                    NativeMethods.POINT pt;
                    NativeMethods.GetCursorPos(out pt);
                    return new Dictionary<string, object>
                    {
                        { "width", bounds.Width },
                        { "height", bounds.Height },
                        { "cursorX", pt.X },
                        { "cursorY", pt.Y }
                    };
                }

                case "mouse_move_rel":
                {
                    int dx = GetInt(req, "dx");
                    int dy = GetInt(req, "dy");
                    NativeMethods.POINT pt;
                    NativeMethods.GetCursorPos(out pt);
                    Rectangle bounds = Screen.PrimaryScreen.Bounds;
                    int nextX = Math.Max(0, Math.Min(bounds.Width - 1, pt.X + dx));
                    int nextY = Math.Max(0, Math.Min(bounds.Height - 1, pt.Y + dy));
                    NativeMethods.SetCursorPos(nextX, nextY);
                    return new Dictionary<string, object> { { "x", nextX }, { "y", nextY } };
                }

                case "mouse_move_abs":
                {
                    double nx = Math.Max(0.0, Math.Min(1.0, GetDouble(req, "nx")));
                    double ny = Math.Max(0.0, Math.Min(1.0, GetDouble(req, "ny")));
                    Rectangle bounds = Screen.PrimaryScreen.Bounds;
                    int x = (int)Math.Round(nx * Math.Max(1, bounds.Width - 1));
                    int y = (int)Math.Round(ny * Math.Max(1, bounds.Height - 1));
                    NativeMethods.SetCursorPos(x, y);
                    return new Dictionary<string, object> { { "x", x }, { "y", y } };
                }

                case "mouse_click":
                {
                    string button = GetString(req, "button", "left").ToLowerInvariant();
                    string action = GetString(req, "action", "click").ToLowerInvariant();
                    MouseClick(button, action);
                    return true;
                }

                case "mouse_scroll":
                {
                    int dx = GetInt(req, "dx");
                    int dy = GetInt(req, "dy");
                    var inputs = new List<NativeMethods.INPUT>();
                    if (dy != 0)
                    {
                        inputs.Add(CreateMouseInput(0, 0, unchecked((uint)dy), NativeMethods.MOUSEEVENTF_WHEEL));
                    }
                    if (dx != 0)
                    {
                        inputs.Add(CreateMouseInput(0, 0, unchecked((uint)dx), NativeMethods.MOUSEEVENTF_HWHEEL));
                    }
                    if (inputs.Count > 0)
                    {
                        NativeMethods.SendInput((uint)inputs.Count, inputs.ToArray(), Marshal.SizeOf(typeof(NativeMethods.INPUT)));
                    }
                    return true;
                }

                case "key_text":
                {
                    string text = GetString(req, "text", "");
                    TypeUnicodeText(text);
                    return true;
                }

                case "key_combo":
                {
                    var keysObj = req.ContainsKey("keys") ? req["keys"] as System.Collections.IEnumerable : null;
                    var keys = new List<string>();
                    if (keysObj != null)
                    {
                        foreach (object k in keysObj)
                        {
                            if (k != null) keys.Add(k.ToString().Trim().ToLowerInvariant());
                        }
                    }
                    SendKeyCombo(keys);
                    return true;
                }

                case "windows_list":
                    return ListWindows();

                case "window_action":
                {
                    long hwndVal = Convert.ToInt64(req["hwnd"]);
                    string action = GetString(req, "action", "focus").ToLowerInvariant();
                    return WindowAction(new IntPtr(hwndVal), action);
                }

                case "app_launch":
                {
                    string target = GetString(req, "target", "");
                    string args = GetString(req, "args", "");
                    if (string.IsNullOrWhiteSpace(target)) throw new ArgumentException("target is required");
                    var psi = new ProcessStartInfo
                    {
                        FileName = target,
                        Arguments = args,
                        UseShellExecute = true
                    };
                    var proc = Process.Start(psi);
                    return new Dictionary<string, object>
                    {
                        { "launched", target },
                        { "pid", proc != null ? proc.Id : 0 }
                    };
                }

                case "clipboard_get":
                    return RunSta(() => Clipboard.ContainsText() ? Clipboard.GetText() : "");

                case "clipboard_set":
                {
                    string text = GetString(req, "text", "");
                    RunSta(() =>
                    {
                        if (string.IsNullOrEmpty(text)) Clipboard.Clear();
                        else Clipboard.SetText(text);
                        return true;
                    });
                    return true;
                }

                case "screen_grab":
                {
                    int quality = Math.Max(25, Math.Min(90, GetInt(req, "quality", 48)));
                    int maxWidth = Math.Max(320, Math.Min(1920, GetInt(req, "maxWidth", 800)));
                    bool force = req.ContainsKey("force") && req["force"] != null && Convert.ToBoolean(req["force"]);
                    return CaptureScreenBase64(quality, maxWidth, force);
                }

                case "system_action":
                {
                    string action = GetString(req, "action", "").ToLowerInvariant();
                    return PerformSystemAction(action);
                }

                default:
                    throw new InvalidOperationException("Unknown command: " + cmd);
            }
        }

        private static NativeMethods.INPUT CreateMouseInput(int dx, int dy, uint mouseData, uint flags)
        {
            return new NativeMethods.INPUT
            {
                type = NativeMethods.INPUT_MOUSE,
                u = new NativeMethods.InputUnion
                {
                    mi = new NativeMethods.MOUSEINPUT
                    {
                        dx = dx,
                        dy = dy,
                        mouseData = mouseData,
                        dwFlags = flags,
                        time = 0,
                        dwExtraInfo = IntPtr.Zero
                    }
                }
            };
        }

        private static NativeMethods.INPUT CreateKeyInput(ushort vk, ushort scan, uint flags)
        {
            return new NativeMethods.INPUT
            {
                type = NativeMethods.INPUT_KEYBOARD,
                u = new NativeMethods.InputUnion
                {
                    ki = new NativeMethods.KEYBDINPUT
                    {
                        wVk = vk,
                        wScan = scan,
                        dwFlags = flags,
                        time = 0,
                        dwExtraInfo = IntPtr.Zero
                    }
                }
            };
        }

        private static void MouseClick(string button, string action)
        {
            uint downFlag = NativeMethods.MOUSEEVENTF_LEFTDOWN;
            uint upFlag = NativeMethods.MOUSEEVENTF_LEFTUP;
            if (button == "right")
            {
                downFlag = NativeMethods.MOUSEEVENTF_RIGHTDOWN;
                upFlag = NativeMethods.MOUSEEVENTF_RIGHTUP;
            }
            else if (button == "middle")
            {
                downFlag = NativeMethods.MOUSEEVENTF_MIDDLEDOWN;
                upFlag = NativeMethods.MOUSEEVENTF_MIDDLEUP;
            }

            var list = new List<NativeMethods.INPUT>();
            if (action == "down")
            {
                list.Add(CreateMouseInput(0, 0, 0, downFlag));
            }
            else if (action == "up")
            {
                list.Add(CreateMouseInput(0, 0, 0, upFlag));
            }
            else if (action == "dblclick")
            {
                list.Add(CreateMouseInput(0, 0, 0, downFlag));
                list.Add(CreateMouseInput(0, 0, 0, upFlag));
                list.Add(CreateMouseInput(0, 0, 0, downFlag));
                list.Add(CreateMouseInput(0, 0, 0, upFlag));
            }
            else
            {
                list.Add(CreateMouseInput(0, 0, 0, downFlag));
                list.Add(CreateMouseInput(0, 0, 0, upFlag));
            }

            NativeMethods.SendInput((uint)list.Count, list.ToArray(), Marshal.SizeOf(typeof(NativeMethods.INPUT)));
        }

        private static void TypeUnicodeText(string text)
        {
            if (string.IsNullOrEmpty(text)) return;
            var list = new List<NativeMethods.INPUT>();
            for (int i = 0; i < text.Length; i++)
            {
                char ch = text[i];
                if (ch == '\r') continue;
                if (ch == '\n')
                {
                    list.Add(CreateKeyInput(0x0D, 0, 0));
                    list.Add(CreateKeyInput(0x0D, 0, NativeMethods.KEYEVENTF_KEYUP));
                    continue;
                }
                list.Add(CreateKeyInput(0, ch, NativeMethods.KEYEVENTF_UNICODE));
                list.Add(CreateKeyInput(0, ch, NativeMethods.KEYEVENTF_UNICODE | NativeMethods.KEYEVENTF_KEYUP));
            }
            if (list.Count > 0)
            {
                NativeMethods.SendInput((uint)list.Count, list.ToArray(), Marshal.SizeOf(typeof(NativeMethods.INPUT)));
            }
        }

        private static void SendKeyCombo(List<string> keys)
        {
            if (keys.Count == 0) return;
            var vks = new List<ushort>();
            foreach (string k in keys)
            {
                ushort vk = ResolveVirtualKey(k);
                if (vk != 0) vks.Add(vk);
            }
            if (vks.Count == 0) return;

            var list = new List<NativeMethods.INPUT>();
            foreach (ushort vk in vks)
            {
                uint flags = ExtendedKeys.Contains(vk) ? NativeMethods.KEYEVENTF_EXTENDEDKEY : 0;
                list.Add(CreateKeyInput(vk, 0, flags));
            }
            for (int i = vks.Count - 1; i >= 0; i--)
            {
                ushort vk = vks[i];
                uint flags = NativeMethods.KEYEVENTF_KEYUP | (ExtendedKeys.Contains(vk) ? NativeMethods.KEYEVENTF_EXTENDEDKEY : 0);
                list.Add(CreateKeyInput(vk, 0, flags));
            }

            NativeMethods.SendInput((uint)list.Count, list.ToArray(), Marshal.SizeOf(typeof(NativeMethods.INPUT)));
        }

        private static ushort ResolveVirtualKey(string key)
        {
            ushort vk;
            if (KeyMap.TryGetValue(key, out vk)) return vk;
            if (key.Length == 1)
            {
                char ch = key[0];
                if (ch >= 'a' && ch <= 'z') return (ushort)(char.ToUpperInvariant(ch));
                if (ch >= '0' && ch <= '9') return (ushort)ch;
                short scanned = NativeMethods.VkKeyScan(ch);
                if (scanned != -1) return (ushort)(scanned & 0xFF);
            }
            return 0;
        }

        private static Dictionary<string, ushort> BuildKeyMap()
        {
            var m = new Dictionary<string, ushort>(StringComparer.OrdinalIgnoreCase)
            {
                { "ctrl", 0x11 }, { "control", 0x11 },
                { "alt", 0x12 }, { "menu", 0x12 },
                { "shift", 0x10 },
                { "win", 0x5B }, { "lwin", 0x5B }, { "meta", 0x5B },
                { "enter", 0x0D }, { "return", 0x0D },
                { "esc", 0x1B }, { "escape", 0x1B },
                { "tab", 0x09 },
                { "backspace", 0x08 }, { "bksp", 0x08 },
                { "delete", 0x2E }, { "del", 0x2E },
                { "insert", 0x2D }, { "ins", 0x2D },
                { "space", 0x20 },
                { "home", 0x24 }, { "end", 0x23 },
                { "pgup", 0x21 }, { "pageup", 0x21 },
                { "pgdn", 0x22 }, { "pagedown", 0x22 },
                { "left", 0x25 }, { "up", 0x26 }, { "right", 0x27 }, { "down", 0x28 },
                { "printscreen", 0x2C }, { "prtsc", 0x2C },
                { "capslock", 0x14 },
                { "plus", 0xBB }, { "=", 0xBB },
                { "minus", 0xBD }, { "-", 0xBD },
                { "/", 0xBF }, { ".", 0xBE }, { ",", 0xBC },
                { "vol_mute", 0xAD }, { "vol_down", 0xAE }, { "vol_up", 0xAF },
                { "media_next", 0xB0 }, { "media_prev", 0xB1 }, { "media_stop", 0xB2 }, { "media_play", 0xB3 }
            };
            for (int f = 1; f <= 12; f++)
            {
                m["f" + f] = (ushort)(0x6F + f);
            }
            return m;
        }

        private static List<Dictionary<string, object>> ListWindows()
        {
            var results = new List<Dictionary<string, object>>();
            IntPtr fg = NativeMethods.GetForegroundWindow();

            NativeMethods.EnumWindows((hWnd, lParam) =>
            {
                if (!NativeMethods.IsWindowVisible(hWnd)) return true;
                int len = NativeMethods.GetWindowTextLength(hWnd);
                if (len <= 0) return true;

                var sb = new StringBuilder(len + 1);
                NativeMethods.GetWindowText(hWnd, sb, sb.Capacity);
                string title = sb.ToString().Trim();
                if (string.IsNullOrEmpty(title)) return true;
                if (title == "Program Manager" || title == "Windows Input Experience" || title == "Settings" && len < 2)
                {
                    if (title == "Program Manager" || title == "Windows Input Experience") return true;
                }

                uint pid;
                NativeMethods.GetWindowThreadProcessId(hWnd, out pid);
                string procName = "unknown";
                try
                {
                    using (var p = Process.GetProcessById((int)pid))
                    {
                        procName = p.ProcessName;
                    }
                }
                catch { }

                if (procName.Equals("TextInputHost", StringComparison.OrdinalIgnoreCase)) return true;

                results.Add(new Dictionary<string, object>
                {
                    { "hwnd", hWnd.ToInt64() },
                    { "title", title },
                    { "processName", procName },
                    { "pid", pid },
                    { "isForeground", hWnd == fg },
                    { "isMinimized", NativeMethods.IsIconic(hWnd) },
                    { "isMaximized", NativeMethods.IsZoomed(hWnd) }
                });
                return true;
            }, IntPtr.Zero);

            return results;
        }

        private static bool WindowAction(IntPtr hWnd, string action)
        {
            switch (action)
            {
                case "minimize":
                    return NativeMethods.ShowWindow(hWnd, NativeMethods.SW_SHOWMINIMIZED);
                case "maximize":
                    return NativeMethods.ShowWindow(hWnd, NativeMethods.SW_SHOWMAXIMIZED);
                case "restore":
                    return NativeMethods.ShowWindow(hWnd, NativeMethods.SW_RESTORE);
                case "close":
                    return NativeMethods.PostMessage(hWnd, NativeMethods.WM_CLOSE, IntPtr.Zero, IntPtr.Zero) != IntPtr.Zero;
                case "focus":
                default:
                {
                    if (NativeMethods.IsIconic(hWnd))
                    {
                        NativeMethods.ShowWindow(hWnd, NativeMethods.SW_RESTORE);
                    }
                    IntPtr fg = NativeMethods.GetForegroundWindow();
                    uint dummy;
                    uint fgThread = fg != IntPtr.Zero ? NativeMethods.GetWindowThreadProcessId(fg, out dummy) : 0;
                    uint curThread = NativeMethods.GetCurrentThreadId();
                    bool attached = false;
                    if (fgThread != 0 && fgThread != curThread)
                    {
                        attached = NativeMethods.AttachThreadInput(curThread, fgThread, true);
                    }
                    try
                    {
                        NativeMethods.BringWindowToTop(hWnd);
                        NativeMethods.SetForegroundWindow(hWnd);
                    }
                    finally
                    {
                        if (attached)
                        {
                            NativeMethods.AttachThreadInput(curThread, fgThread, false);
                        }
                    }
                    return true;
                }
            }
        }

        private static Dictionary<string, object> CaptureScreenBase64(int quality, int maxWidth, bool force)
        {
            Rectangle bounds = Screen.PrimaryScreen.Bounds;

            if (_rawBmp == null || _rawW != bounds.Width || _rawH != bounds.Height)
            {
                if (_rawGfx != null) _rawGfx.Dispose();
                if (_rawBmp != null) _rawBmp.Dispose();
                _rawW = bounds.Width;
                _rawH = bounds.Height;
                _rawBmp = new Bitmap(_rawW, _rawH, PixelFormat.Format32bppPArgb);
                _rawGfx = Graphics.FromImage(_rawBmp);
                _rawGfx.CompositingMode = CompositingMode.SourceCopy;
            }

            try
            {
                _rawGfx.CopyFromScreen(bounds.Location, Point.Empty, bounds.Size);
            }
            catch (Win32Exception)
            {
                return new Dictionary<string, object> { { "unchanged", true }, { "secureDesktop", true } };
            }

            int cursorX = -1;
            int cursorY = -1;
            try
            {
                var ci = new NativeMethods.CURSORINFO { cbSize = Marshal.SizeOf(typeof(NativeMethods.CURSORINFO)) };
                if (NativeMethods.GetCursorInfo(out ci) && (ci.flags & NativeMethods.CURSOR_SHOWING) != 0 && ci.hCursor != IntPtr.Zero)
                {
                    cursorX = ci.ptScreenPos.X - bounds.Left;
                    cursorY = ci.ptScreenPos.Y - bounds.Top;
                    int drawX = cursorX;
                    int drawY = cursorY;
                    NativeMethods.ICONINFO ii;
                    if (NativeMethods.GetIconInfo(ci.hCursor, out ii))
                    {
                        try
                        {
                            drawX -= ii.xHotspot;
                            drawY -= ii.yHotspot;
                        }
                        finally
                        {
                            if (ii.hbmMask != IntPtr.Zero) NativeMethods.DeleteObject(ii.hbmMask);
                            if (ii.hbmColor != IntPtr.Zero) NativeMethods.DeleteObject(ii.hbmColor);
                        }
                    }
                    IntPtr hdc = _rawGfx.GetHdc();
                    try
                    {
                        NativeMethods.DrawIconEx(hdc, drawX, drawY, ci.hCursor, 0, 0, 0, IntPtr.Zero, NativeMethods.DI_NORMAL);
                    }
                    finally
                    {
                        _rawGfx.ReleaseHdc(hdc);
                    }
                }
            }
            catch { }

            int targetW = bounds.Width;
            int targetH = bounds.Height;
            if (targetW > maxWidth)
            {
                targetH = (int)Math.Round(bounds.Height * ((double)maxWidth / bounds.Width));
                targetW = maxWidth;
            }

            Bitmap sourceToEncode = _rawBmp;
            if (targetW != bounds.Width)
            {
                if (_scaledBmp == null || _scaledW != targetW || _scaledH != targetH)
                {
                    if (_scaledGfx != null) _scaledGfx.Dispose();
                    if (_scaledBmp != null) _scaledBmp.Dispose();
                    _scaledW = targetW;
                    _scaledH = targetH;
                    _scaledBmp = new Bitmap(targetW, targetH, PixelFormat.Format32bppPArgb);
                    _scaledGfx = Graphics.FromImage(_scaledBmp);
                    _scaledGfx.CompositingMode = CompositingMode.SourceCopy;
                    _scaledGfx.InterpolationMode = InterpolationMode.Low;
                    _scaledGfx.CompositingQuality = CompositingQuality.HighSpeed;
                    _scaledGfx.PixelOffsetMode = PixelOffsetMode.HighSpeed;
                }
                _scaledGfx.DrawImage(_rawBmp, 0, 0, targetW, targetH);
                sourceToEncode = _scaledBmp;
            }

            _frameStream.SetLength(0);
            _frameStream.Position = 0;

            ImageCodecInfo jpegCodec = GetJpegCodec();
            if (jpegCodec != null)
            {
                using (var encParams = new EncoderParameters(1))
                {
                    encParams.Param[0] = new EncoderParameter(System.Drawing.Imaging.Encoder.Quality, (long)quality);
                    sourceToEncode.Save(_frameStream, jpegCodec, encParams);
                }
            }
            else
            {
                sourceToEncode.Save(_frameStream, ImageFormat.Jpeg);
            }

            byte[] buf = _frameStream.GetBuffer();
            int len = (int)_frameStream.Length;
            ulong sig = ComputeFastSignature(buf, len);

            if (!force &&
                sig == _lastFrameSig &&
                cursorX == _lastCursorX &&
                cursorY == _lastCursorY &&
                quality == _lastQuality &&
                maxWidth == _lastMaxW)
            {
                return new Dictionary<string, object> { { "unchanged", true } };
            }

            _lastFrameSig = sig;
            _lastCursorX = cursorX;
            _lastCursorY = cursorY;
            _lastQuality = quality;
            _lastMaxW = maxWidth;

            return new Dictionary<string, object>
            {
                { "mime", "image/jpeg" },
                { "width", bounds.Width },
                { "height", bounds.Height },
                { "scaledWidth", targetW },
                { "scaledHeight", targetH },
                { "base64", Convert.ToBase64String(buf, 0, len) }
            };
        }

        private static ulong ComputeFastSignature(byte[] buf, int len)
        {
            ulong h = (ulong)len * 1099511628211UL;
            int step = Math.Max(1, len / 96);
            for (int i = 0; i < len; i += step)
            {
                h ^= buf[i];
                h *= 1099511628211UL;
            }
            return h;
        }

        private static ImageCodecInfo GetJpegCodec()
        {
            if (_cachedJpegCodec != null) return _cachedJpegCodec;
            ImageCodecInfo[] codecs = ImageCodecInfo.GetImageEncoders();
            foreach (ImageCodecInfo codec in codecs)
            {
                if (codec.FormatID == ImageFormat.Jpeg.Guid)
                {
                    _cachedJpegCodec = codec;
                    return codec;
                }
            }
            return null;
        }

        private static bool PerformSystemAction(string action)
        {
            switch (action)
            {
                case "lock":
                    return NativeMethods.LockWorkStation();
                case "sleep":
                    return Application.SetSuspendState(PowerState.Suspend, false, false);
                case "desktop":
                    SendKeyCombo(new List<string> { "win", "d" });
                    return true;
                case "vol_up":
                case "vol_down":
                case "vol_mute":
                case "media_play":
                case "media_next":
                case "media_prev":
                    SendKeyCombo(new List<string> { action });
                    return true;
                default:
                    throw new InvalidOperationException("Unknown system action: " + action);
            }
        }

        private static T RunSta<T>(Func<T> fn)
        {
            T result = default(T);
            Exception error = null;
            var t = new Thread(() =>
            {
                try { result = fn(); }
                catch (Exception ex) { error = ex; }
            });
            t.SetApartmentState(ApartmentState.STA);
            t.Start();
            t.Join();
            if (error != null) throw error;
            return result;
        }
    }
}

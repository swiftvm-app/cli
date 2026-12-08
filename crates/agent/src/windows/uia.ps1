# Makes the program that reads and works the parts of the desktop through UI Automation, for the
# guest's agent: this script holds its source, and compiles it with the compiler of the .NET
# Framework 4 that every Windows has, from Windows PowerShell 5.1. The agent runs this once, as the
# system, and then runs the program it makes, in the session of the account at the screen: starting
# PowerShell for every look would cost more than a second of the two it gets.
#
#   <program> look   says what is on the screen as JSON: SVM_FRONT=1 for the application in
#                    front only, SVM_APP for the applications that have this in their name.
#   <program> act    does SVM_ACTION (press, focus or set, which takes SVM_TEXT) to the part
#                    whose id SVM_KEY is.
#
# The program is written in C# 5: that is what Windows PowerShell 5.1 compiles.
param([Parameter(Mandatory)][string]$Output)

$ErrorActionPreference = 'Stop'

$source = @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Automation;

namespace Svm
{
    public static class Program
    {
        [MTAThread]
        public static int Main(string[] arguments)
        {
            try
            {
                if (arguments.Length == 1 && arguments[0] == "look")
                {
                    Desk.Look(Environment.GetEnvironmentVariable("SVM_FRONT") == "1", Environment.GetEnvironmentVariable("SVM_APP"));
                    return 0;
                }
                if (arguments.Length == 1 && arguments[0] == "act")
                {
                    Desk.Act(Environment.GetEnvironmentVariable("SVM_KEY") ?? "", Environment.GetEnvironmentVariable("SVM_ACTION") ?? "", Environment.GetEnvironmentVariable("SVM_TEXT"));
                    return 0;
                }
                Console.Error.WriteLine("Say look or act.");
                return 2;
            }
            catch (Exception error)
            {
                Console.Error.WriteLine(error.Message);
                return 1;
            }
        }
    }

    public static class Desk
    {
        const int NodeLimit = 3000, ChildLimit = 500, DepthLimit = 32, TextLimit = 200, ValueLimit = 2000;
        // How long a window gets to say what is in it: the one in front, any other, and all of them.
        const int FrontPatience = 8000, WindowPatience = 1500, TreePatience = 12000, ListPatience = 5000;

        static class Native
        {
            [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
            [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string kind, string title);
            [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string kind, string title);
            [DllImport("user32.dll")] public static extern IntPtr GetWindow(IntPtr window, uint relation);
            [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr window);
            [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
            public delegate bool Visit(IntPtr window, IntPtr data);
            [DllImport("user32.dll")] public static extern bool EnumChildWindows(IntPtr parent, Visit visit, IntPtr data);
            [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr window, StringBuilder name, int size);
            [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
            [DllImport("user32.dll")] public static extern int GetSystemMetrics(int index);
            [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr context);
            [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
            [DllImport("user32.dll")] public static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
            [DllImport("user32.dll")] public static extern bool CloseDesktop(IntPtr desktop);
            [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr window, int attribute, out int value, int size);
        }

        class Node
        {
            public string Id, Role, Name, Description, Value, Identifier;
            public List<string> States = new List<string>();
            public int[] Bounds;
            public List<Node> Children = new List<Node>();
        }

        class Reading
        {
            public int Count;
            public bool Truncated;
            public readonly HashSet<string> Seen = new HashSet<string>();
        }

        // A top-level window of the desktop, as the desktop's own children say it.
        class Top
        {
            public AutomationElement Element;
            public IntPtr Handle;
            public int[] Runtime;
            public uint Process;
            public string Application;
        }

        // Places are in pixels here, at whatever the display's scale is: so the process counts in pixels.
        static string Aware()
        {
            try
            {
                // Per monitor, version 2.
                if (Native.SetProcessDpiAwarenessContext(new IntPtr(-4))) return null;
            }
            catch (Exception) { }
            try
            {
                if (Native.SetProcessDPIAware()) return null;
            }
            catch (Exception) { }
            return "The reader couldn't count in pixels, so what it says of places is in scaled points.";
        }

        static void Add(CacheRequest request, params AutomationProperty[] properties)
        {
            foreach (var property in properties) request.Add(property);
        }

        static CacheRequest Request()
        {
            var request = new CacheRequest();
            request.AutomationElementMode = AutomationElementMode.Full;
            request.TreeFilter = Automation.ControlViewCondition;
            request.TreeScope = TreeScope.Element | TreeScope.Descendants;
            Add(request,
                AutomationElement.NameProperty, AutomationElement.AutomationIdProperty, AutomationElement.RuntimeIdProperty,
                AutomationElement.ControlTypeProperty, AutomationElement.BoundingRectangleProperty,
                AutomationElement.IsEnabledProperty, AutomationElement.HasKeyboardFocusProperty, AutomationElement.IsOffscreenProperty,
                AutomationElement.HelpTextProperty, AutomationElement.IsValuePatternAvailableProperty,
                AutomationElement.IsRangeValuePatternAvailableProperty,
                ValuePattern.ValueProperty, ValuePattern.IsReadOnlyProperty, RangeValuePattern.ValueProperty,
                TogglePattern.ToggleStateProperty, SelectionItemPattern.IsSelectedProperty,
                ExpandCollapsePattern.ExpandCollapseStateProperty);
            return request;
        }

        static string Shown(string text, int most)
        {
            if (string.IsNullOrEmpty(text)) return null;
            return text.Length > most ? text.Substring(0, most) : text;
        }

        static string Dotted(IEnumerable<int> numbers)
        {
            return string.Join(".", new List<int>(numbers).ConvertAll(delegate(int number) { return number.ToString(CultureInfo.InvariantCulture); }).ToArray());
        }

        // What Act finds a part by again: its window's handle, or its runtime id where the window has
        // none, then the part's runtime id and where it is in its window.
        static string Key(Top window, int[] runtime, List<int> path)
        {
            return window.Handle.ToInt64().ToString(CultureInfo.InvariantCulture) + ":"
                + (window.Handle == IntPtr.Zero && window.Runtime != null ? Dotted(window.Runtime) : "") + ":"
                + (runtime == null ? "" : Dotted(runtime)) + ":" + Dotted(path);
        }

        static readonly Dictionary<uint, string> programs = new Dictionary<uint, string>();

        static string ProgramOf(uint process)
        {
            string name;
            if (programs.TryGetValue(process, out name)) return name;
            try
            {
                using (var running = Process.GetProcessById((int)process)) name = running.ProcessName;
            }
            catch (Exception)
            {
                name = null;
            }
            programs[process] = name;
            return name;
        }

        // What a window's application is called: its program, but for what Windows itself draws.
        static string ApplicationName(string kind, uint process)
        {
            switch (kind)
            {
                case "Shell_TrayWnd":
                case "Shell_SecondaryTrayWnd":
                    return "Taskbar";
                case "Progman":
                case "WorkerW":
                    return "Desktop";
            }
            if (process == (uint)Process.GetCurrentProcess().Id) return null;
            return ProgramOf(process);
        }

        // Whether what is on the screen isn't the account's desktop: its lock screen, or the question
        // that an elevation asks on a desktop of its own.
        static bool IsScreenElsewhere(IntPtr foreground)
        {
            var input = Native.OpenInputDesktop(0, false, 0x0100);
            if (input == IntPtr.Zero) return true;
            Native.CloseDesktop(input);
            if (foreground == IntPtr.Zero) return false;
            uint process;
            Native.GetWindowThreadProcessId(foreground, out process);
            var name = ProgramOf(process);
            return string.Equals(name, "LockApp", StringComparison.OrdinalIgnoreCase)
                || string.Equals(name, "LogonUI", StringComparison.OrdinalIgnoreCase)
                || string.Equals(name, "consent", StringComparison.OrdinalIgnoreCase);
        }

        // Runs `work` on a thread of its own, as a program that doesn't answer holds up whoever asks it
        // for as long as it likes. False if it hasn't ended by `patience`, or has failed.
        static bool Within(int patience, ThreadStart work)
        {
            bool done = false;
            var thread = new Thread(delegate()
            {
                try
                {
                    work();
                    done = true;
                }
                catch (Exception)
                {
                }
            });
            thread.IsBackground = true;
            thread.SetApartmentState(ApartmentState.MTA);
            thread.Start();
            return thread.Join(patience) && done;
        }

        // The windows of the desktop, from the front to the back, that are shown. Windows' own panels,
        // as the taskbar and Start, sit in layers that its window lists leave out for a program such as
        // this one, but this is how they are found.
        static List<Top> Windows(IntPtr foreground)
        {
            var found = new List<Top>();
            var request = new CacheRequest();
            request.TreeScope = TreeScope.Element | TreeScope.Children;
            Add(request,
                AutomationElement.NameProperty, AutomationElement.ClassNameProperty, AutomationElement.NativeWindowHandleProperty,
                AutomationElement.ProcessIdProperty, AutomationElement.IsOffscreenProperty,
                AutomationElement.BoundingRectangleProperty, AutomationElement.RuntimeIdProperty);
            AutomationElement root = null;
            if (!Within(ListPatience, delegate() { using (request.Activate()) root = AutomationElement.RootElement; })
                || root == null)
            {
                throw new InvalidOperationException("The desktop didn't say which windows it has.");
            }
            foreach (AutomationElement child in root.CachedChildren) Consider(child, found);
            // What the desktop leaves out of its list for a program such as this one: the windows of
            // Windows' own panels. The taskbar is there to be asked for by its class, and whatever has
            // the keyboard, as Start or the quick settings do while they are open, by its handle.
            var asked = new List<IntPtr>();
            asked.Add(foreground);
            asked.Add(Native.FindWindow("Shell_TrayWnd", null));
            for (var tray = Native.FindWindowEx(IntPtr.Zero, IntPtr.Zero, "Shell_SecondaryTrayWnd", null); tray != IntPtr.Zero; tray = Native.FindWindowEx(IntPtr.Zero, tray, "Shell_SecondaryTrayWnd", null))
            {
                asked.Add(tray);
            }
            // And the panels of the shell, as Start and the quick settings, which are windows of this class
            // that are only there to be seen while they are open.
            for (var panel = Native.FindWindowEx(IntPtr.Zero, IntPtr.Zero, "Windows.UI.Core.CoreWindow", null); panel != IntPtr.Zero; panel = Native.FindWindowEx(IntPtr.Zero, panel, "Windows.UI.Core.CoreWindow", null))
            {
                asked.Add(panel);
            }
            foreach (var handle in asked)
            {
                if (handle == IntPtr.Zero || found.Exists(delegate(Top top) { return top.Handle == handle; })) continue;
                AutomationElement element = null;
                var window = handle;
                if (Within(ListPatience, delegate() { using (request.Activate()) element = AutomationElement.FromHandle(window); }) && element != null)
                {
                    Consider(element, found);
                }
            }
            return found;
        }

        // The windows inside `window` that hold what Windows' own panels draw with XAML: the taskbar
        // and Start say nothing of them through the window that has them, and have to be asked of each.
        static List<IntPtr> Islands(IntPtr window)
        {
            var found = new List<IntPtr>();
            if (window == IntPtr.Zero) return found;
            Native.EnumChildWindows(window, delegate(IntPtr child, IntPtr unused)
            {
                var kind = new StringBuilder(128);
                Native.GetClassName(child, kind, kind.Capacity);
                if (kind.ToString().StartsWith("Windows.UI.Input.InputSite") && Native.IsWindowVisible(child)) found.Add(child);
                return true;
            }, IntPtr.Zero);
            return found;
        }

        // Adds the window that `child` is, if it is one that is shown.
        static void Consider(AutomationElement child, List<Top> found)
        {
            try
            {
                if (Equals(child.GetCachedPropertyValue(AutomationElement.IsOffscreenProperty), true)) return;
                var rect = child.GetCachedPropertyValue(AutomationElement.BoundingRectangleProperty);
                if (!(rect is System.Windows.Rect)) return;
                var bounds = (System.Windows.Rect)rect;
                if (bounds.IsEmpty || bounds.Width < 4 || bounds.Height < 4) return;
                var top = new Top();
                top.Element = child;
                top.Handle = new IntPtr((int)child.GetCachedPropertyValue(AutomationElement.NativeWindowHandleProperty));
                top.Runtime = child.GetCachedPropertyValue(AutomationElement.RuntimeIdProperty, true) as int[];
                top.Process = (uint)(int)child.GetCachedPropertyValue(AutomationElement.ProcessIdProperty);
                if (top.Handle != IntPtr.Zero)
                {
                    // Windows that it keeps ready, and those of other virtual desktops, are there and hidden.
                    int cloaked;
                    if (Native.DwmGetWindowAttribute(top.Handle, 14, out cloaked, sizeof(int)) == 0 && cloaked != 0) return;
                    if (Native.IsIconic(top.Handle)) return;
                }
                top.Application = ApplicationName(child.GetCachedPropertyValue(AutomationElement.ClassNameProperty) as string ?? "", top.Process);
                if (top.Application == null) return;
                found.Add(top);
            }
            catch (Exception)
            {
                // It went away while it was being looked at.
            }
        }

        // What Windows itself knows of a window whose program doesn't answer.
        static Node DescribeShallowly(Top window, bool active)
        {
            var node = new Node();
            node.Id = Key(window, null, new List<int>());
            node.Role = "Window";
            node.Name = Shown(window.Element.GetCachedPropertyValue(AutomationElement.NameProperty) as string, TextLimit);
            if (active) node.States.Add("active");
            var rect = (System.Windows.Rect)window.Element.GetCachedPropertyValue(AutomationElement.BoundingRectangleProperty);
            node.Bounds = new int[] { (int)Math.Round(rect.X), (int)Math.Round(rect.Y), (int)Math.Round(rect.Width), (int)Math.Round(rect.Height) };
            return node;
        }

        static Node Describe(AutomationElement element, Top window, List<int> path, Reading reading, int depth, out bool repeated)
        {
            repeated = false;
            if (reading.Count >= NodeLimit)
            {
                reading.Truncated = true;
                return null;
            }
            try
            {
                // What is off the screen is left out, with what is in it. But a part that says it is off the
                // screen and has no place at all, as the window of a popup does, holds what is shown.
                bool offscreen = Equals(element.GetCachedPropertyValue(AutomationElement.IsOffscreenProperty), true);
                if (offscreen)
                {
                    var place = element.GetCachedPropertyValue(AutomationElement.BoundingRectangleProperty);
                    if (place is System.Windows.Rect && !((System.Windows.Rect)place).IsEmpty) return null;
                }
                // A dialog can be read both by itself and through its owner. Its author's id isn't unique to
                // the element: only the runtime id tells a repeated view from another control.
                var runtime = element.GetCachedPropertyValue(AutomationElement.RuntimeIdProperty, true) as int[];
                if (runtime != null && runtime.Length > 0 && !reading.Seen.Add(Dotted(runtime)))
                {
                    repeated = true;
                    return null;
                }
                reading.Count++;
                var node = new Node();
                node.Id = Key(window, runtime, path);
                var type = element.GetCachedPropertyValue(AutomationElement.ControlTypeProperty) as ControlType;
                string role = type == null ? "Custom" : type.ProgrammaticName;
                node.Role = role.Substring(role.LastIndexOf('.') + 1);
                node.Name = Shown(element.GetCachedPropertyValue(AutomationElement.NameProperty) as string, TextLimit);
                string identifier = element.GetCachedPropertyValue(AutomationElement.AutomationIdProperty, true) as string;
                if (!string.IsNullOrEmpty(identifier)) node.Identifier = identifier;
                node.Description = Shown(element.GetCachedPropertyValue(AutomationElement.HelpTextProperty) as string, TextLimit);

                string value = element.GetCachedPropertyValue(ValuePattern.ValueProperty, true) as string;
                if (value == null && Equals(element.GetCachedPropertyValue(AutomationElement.IsRangeValuePatternAvailableProperty), true))
                {
                    var number = element.GetCachedPropertyValue(RangeValuePattern.ValueProperty, true);
                    if (number is double) value = ((double)number).ToString("0.######", CultureInfo.InvariantCulture);
                }
                node.Value = Shown(value, ValueLimit);

                if (Equals(element.GetCachedPropertyValue(AutomationElement.HasKeyboardFocusProperty), true)) node.States.Add("focused");
                if (Equals(element.GetCachedPropertyValue(SelectionItemPattern.IsSelectedProperty, true), true)) node.States.Add("selected");
                if (Equals(element.GetCachedPropertyValue(TogglePattern.ToggleStateProperty, true), ToggleState.On)) node.States.Add("checked");
                if (Equals(element.GetCachedPropertyValue(AutomationElement.IsEnabledProperty), false)) node.States.Add("disabled");
                if (Equals(element.GetCachedPropertyValue(ExpandCollapsePattern.ExpandCollapseStateProperty, true), ExpandCollapseState.Expanded)) node.States.Add("expanded");
                if (Equals(element.GetCachedPropertyValue(AutomationElement.IsValuePatternAvailableProperty), true)
                    && Equals(element.GetCachedPropertyValue(ValuePattern.IsReadOnlyProperty, true), false)
                    && (type == ControlType.Edit || type == ControlType.Document || type == ControlType.ComboBox))
                {
                    node.States.Add("editable");
                }

                var bounds = element.GetCachedPropertyValue(AutomationElement.BoundingRectangleProperty);
                if (bounds is System.Windows.Rect)
                {
                    var rect = (System.Windows.Rect)bounds;
                    if (!rect.IsEmpty && rect.Width > 0 && rect.Height > 0)
                    {
                        node.Bounds = new int[] { (int)Math.Round(rect.X), (int)Math.Round(rect.Y), (int)Math.Round(rect.Width), (int)Math.Round(rect.Height) };
                    }
                }
                if (depth > 0)
                {
                    int index = -1;
                    foreach (AutomationElement child in element.CachedChildren)
                    {
                        index++;
                        if (index >= ChildLimit)
                        {
                            reading.Truncated = true;
                            break;
                        }
                        path.Add(index);
                        bool childRepeated;
                        var described = Describe(child, window, path, reading, depth - 1, out childRepeated);
                        path.RemoveAt(path.Count - 1);
                        if (described != null) node.Children.Add(described);
                    }
                }
                else if (element.CachedChildren.Count > 0) reading.Truncated = true;
                if (offscreen && node.Children.Count == 0) return null;
                return node;
            }
            catch (Exception)
            {
                // It may have gone away, or merely failed to answer.
                reading.Truncated = true;
                return null;
            }
        }

        // ---- the JSON that the host reads

        static void Quote(StringBuilder to, string text)
        {
            to.Append('"');
            foreach (char character in text)
            {
                switch (character)
                {
                    case '"': to.Append("\\\""); break;
                    case '\\': to.Append("\\\\"); break;
                    case '\n': to.Append("\\n"); break;
                    case '\r': to.Append("\\r"); break;
                    case '\t': to.Append("\\t"); break;
                    default:
                        if (character < 0x20) to.Append("\\u").Append(((int)character).ToString("x4"));
                        else to.Append(character);
                        break;
                }
            }
            to.Append('"');
        }

        static void Write(StringBuilder to, Node node)
        {
            to.Append("{\"id\":");
            Quote(to, node.Id);
            if (node.Identifier != null) { to.Append(",\"identifier\":"); Quote(to, node.Identifier); }
            to.Append(",\"role\":");
            Quote(to, node.Role);
            if (node.Name != null) { to.Append(",\"name\":"); Quote(to, node.Name); }
            if (node.Description != null) { to.Append(",\"description\":"); Quote(to, node.Description); }
            if (node.Value != null) { to.Append(",\"value\":"); Quote(to, node.Value); }
            if (node.States.Count > 0)
            {
                to.Append(",\"states\":[");
                for (int index = 0; index < node.States.Count; index++)
                {
                    if (index > 0) to.Append(',');
                    Quote(to, node.States[index]);
                }
                to.Append(']');
            }
            if (node.Bounds != null)
            {
                to.Append(",\"bounds\":[").Append(node.Bounds[0]).Append(',').Append(node.Bounds[1]).Append(',')
                    .Append(node.Bounds[2]).Append(',').Append(node.Bounds[3]).Append(']');
            }
            if (node.Children.Count > 0)
            {
                to.Append(",\"children\":[");
                for (int index = 0; index < node.Children.Count; index++)
                {
                    if (index > 0) to.Append(',');
                    Write(to, node.Children[index]);
                }
                to.Append(']');
            }
            to.Append('}');
        }

        static void Say(string json)
        {
            var bytes = new UTF8Encoding(false).GetBytes(json);
            using (var output = Console.OpenStandardOutput())
            {
                output.Write(bytes, 0, bytes.Length);
                output.Flush();
            }
        }

        // ---- looking

        public static void Look(bool frontOnly, string only)
        {
            if (string.IsNullOrEmpty(only)) only = null;
            var notes = new List<string>();
            var unaware = Aware();
            if (unaware != null) notes.Add(unaware);
            var clock = Stopwatch.StartNew();
            var foreground = Native.GetForegroundWindow();
            if (IsScreenElsewhere(foreground))
            {
                throw new InvalidOperationException("The screen is locked, or Windows is asking something on its secure desktop.");
            }
            uint foregroundProcess = 0;
            if (foreground != IntPtr.Zero) Native.GetWindowThreadProcessId(foreground, out foregroundProcess);
            // What a dialog belongs to tells the dialog a second time, among all it has itself.
            var owner = foreground == IntPtr.Zero ? IntPtr.Zero : Native.GetWindow(foreground, 4);
            var windows = new List<Top>();
            // With nothing of an application in front, as on a bare desktop, the front is everything there is.
            for (int pass = 0; pass < 2 && windows.Count == 0; pass++)
            {
                foreach (var window in Windows(foreground))
                {
                    if (window.Handle != IntPtr.Zero && window.Handle == owner) continue;
                    if (frontOnly && pass == 0 && (foregroundProcess == 0 || window.Process != foregroundProcess)) continue;
                    if (only != null && window.Application.IndexOf(only, StringComparison.OrdinalIgnoreCase) < 0) continue;
                    if (window.Handle != IntPtr.Zero && window.Handle == foreground) windows.Insert(0, window); else windows.Add(window);
                }
                if (!frontOnly) break;
            }

            // The desktop's own is behind the rest.
            var ordered = windows.FindAll(delegate(Top top) { return top.Application != "Desktop"; });
            ordered.AddRange(windows.FindAll(delegate(Top top) { return top.Application == "Desktop"; }));
            windows = ordered;

            var reading = new Reading();
            var applications = new List<Node>();
            var byName = new Dictionary<string, Node>();
            foreach (var window in windows)
            {
                bool isFront = window.Handle != IntPtr.Zero && window.Handle == foreground;
                int patience = Math.Min(isFront ? FrontPatience : WindowPatience, TreePatience - (int)clock.ElapsedMilliseconds);
                Node part = null;
                if (patience > 0)
                {
                    AutomationElement element = null;
                    if (Within(patience, delegate() { element = window.Element.GetUpdatedCache(Request()); }))
                    {
                        bool repeated;
                        part = Describe(element, window, new List<int>(), reading, DepthLimit, out repeated);
                        if (repeated) continue;
                    }
                }
                if (part == null)
                {
                    // A window is there even if what is in it can't be had. Saying nothing of it would make
                    // another window the one in front.
                    part = DescribeShallowly(window, isFront);
                    reading.Truncated = true;
                }
                else
                {
                    if (isFront) part.States.Insert(0, "active");
                    foreach (var island in Islands(window.Handle))
                    {
                        var inside = new Top();
                        inside.Handle = island;
                        inside.Process = window.Process;
                        inside.Application = window.Application;
                        AutomationElement within = null;
                        var asked = island;
                        var request = Request();
                        bool again;
                        if (Within(Math.Max(WindowPatience, 1), delegate() { using (request.Activate()) within = AutomationElement.FromHandle(asked); })
                            && within != null)
                        {
                            var described = Describe(within, inside, new List<int>(), reading, DepthLimit, out again);
                            if (described != null) part.Children.Add(described);
                        }
                    }
                }
                Node application;
                if (!byName.TryGetValue(window.Application, out application))
                {
                    application = new Node();
                    application.Id = "a" + byName.Count.ToString(CultureInfo.InvariantCulture);
                    application.Role = "application";
                    application.Name = window.Application;
                    byName[window.Application] = application;
                    applications.Add(application);
                }
                if (window.Process == foregroundProcess && !application.States.Contains("active")) application.States.Add("active");
                application.Children.Add(part);
            }

            var json = new StringBuilder("{\"applications\":[");
            for (int index = 0; index < applications.Count; index++)
            {
                if (index > 0) json.Append(',');
                Write(json, applications[index]);
            }
            json.Append(']');
            if (reading.Truncated) json.Append(",\"truncated\":true");
            json.Append(",\"screen\":[").Append(Native.GetSystemMetrics(0)).Append(',').Append(Native.GetSystemMetrics(1)).Append(']');
            if (notes.Count > 0)
            {
                json.Append(",\"notes\":[");
                for (int index = 0; index < notes.Count; index++)
                {
                    if (index > 0) json.Append(',');
                    Quote(json, notes[index]);
                }
                json.Append(']');
            }
            json.Append('}');
            Say(json.ToString());
        }

        // ---- acting

        static AutomationElement Find(string key)
        {
            var fields = key.Split(':');
            long handle;
            if (fields.Length != 4 || !long.TryParse(fields[0], NumberStyles.None, CultureInfo.InvariantCulture, out handle)) return null;
            Func<string, int[]> numbers = delegate(string text)
            {
                return text.Length == 0 ? null : Array.ConvertAll(text.Split('.'), delegate(string number) { return int.Parse(number, CultureInfo.InvariantCulture); });
            };
            int[] windowRuntime = numbers(fields[1]), runtime = numbers(fields[2]);
            AutomationElement root;
            try
            {
                if (handle != 0) root = AutomationElement.FromHandle(new IntPtr(handle));
                else if (windowRuntime != null) root = AutomationElement.RootElement.FindFirst(TreeScope.Children, new PropertyCondition(AutomationElement.RuntimeIdProperty, windowRuntime));
                else return null;
            }
            catch (Exception)
            {
                return null;
            }
            if (root == null) return null;
            // Where it was in its window, if it is still there.
            AutomationElement walked = root;
            if (fields[3].Length > 0)
            {
                foreach (var step in fields[3].Split('.'))
                {
                    int index = int.Parse(step, CultureInfo.InvariantCulture);
                    var child = TreeWalker.ControlViewWalker.GetFirstChild(walked);
                    for (; index > 0 && child != null; index--) child = TreeWalker.ControlViewWalker.GetNextSibling(child);
                    walked = child;
                    if (walked == null) break;
                }
            }
            if (walked != null && (runtime == null || runtime.Length == 0 || SameRuntime(walked, runtime))) return walked;
            if (runtime == null || runtime.Length == 0) return null;
            // Or wherever it has got to.
            return root.FindFirst(TreeScope.Element | TreeScope.Descendants, new PropertyCondition(AutomationElement.RuntimeIdProperty, runtime));
        }

        static bool SameRuntime(AutomationElement element, int[] runtime)
        {
            try
            {
                var found = element.GetRuntimeId();
                if (found.Length != runtime.Length) return false;
                for (int index = 0; index < found.Length; index++) if (found[index] != runtime[index]) return false;
                return true;
            }
            catch (Exception)
            {
                return false;
            }
        }

        public static void Act(string key, string action, string text)
        {
            Aware();
            if (key.StartsWith("a")) throw new InvalidOperationException("An application can't be pressed, set or focused: say which part of it.");
            AutomationElement element = null;
            Exception failure = null;
            if (!Within(10000, delegate()
            {
                try { element = Find(key); }
                catch (Exception error) { failure = error; throw; }
            }) && failure == null)
            {
                throw new InvalidOperationException("The program didn't answer in time.");
            }
            if (failure != null) throw failure;
            if (element == null) throw new InvalidOperationException("Nothing on the screen has that id any more. Look again.");
            object pattern;
            switch (action)
            {
                case "press":
                    if (element.TryGetCurrentPattern(InvokePattern.Pattern, out pattern)) ((InvokePattern)pattern).Invoke();
                    else if (element.TryGetCurrentPattern(TogglePattern.Pattern, out pattern)) ((TogglePattern)pattern).Toggle();
                    else if (element.TryGetCurrentPattern(SelectionItemPattern.Pattern, out pattern)) ((SelectionItemPattern)pattern).Select();
                    else if (element.TryGetCurrentPattern(ExpandCollapsePattern.Pattern, out pattern))
                    {
                        var collapse = (ExpandCollapsePattern)pattern;
                        if (collapse.Current.ExpandCollapseState == ExpandCollapseState.Expanded) collapse.Collapse(); else collapse.Expand();
                    }
                    else throw new InvalidOperationException("It can't be pressed: it takes no press, toggle, selection or expansion.");
                    break;
                case "focus":
                    element.SetFocus();
                    break;
                case "set":
                    if (!element.TryGetCurrentPattern(ValuePattern.Pattern, out pattern))
                    {
                        throw new InvalidOperationException("It doesn't take text this way: it has no value to set.");
                    }
                    var value = (ValuePattern)pattern;
                    if (value.Current.IsReadOnly) throw new InvalidOperationException("It is read-only.");
                    try { element.SetFocus(); } catch (Exception) { }
                    value.SetValue(text ?? "");
                    var now = value.Current.Value ?? "";
                    // Some fields take the text and leave it as it was; the line ends of a field may differ.
                    if (now.Replace("\r\n", "\n").Replace("\r", "\n") != (text ?? "").Replace("\r\n", "\n").Replace("\r", "\n"))
                    {
                        throw new InvalidOperationException("The field took the text but holds something else now (" + Shown(now, 60) + ").");
                    }
                    break;
                default:
                    throw new InvalidOperationException("A part can be pressed, focused or set.");
            }
        }
    }
}
'@

try {
    Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, WindowsBase
    $references = foreach ($name in 'UIAutomationClient', 'UIAutomationTypes', 'WindowsBase') {
        ([AppDomain]::CurrentDomain.GetAssemblies() | Where-Object { $_.GetName().Name -eq $name }).Location
    }
    # The compiler of .NET Framework 4, which Add-Type uses, but told what Add-Type can't be: the
    # program is for x64, which an ARM64 Windows runs too. A program for any processor is a 32-bit
    # image in its file, which a Windows that has dropped 32-bit emulation can't start.
    $compiler = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) 'csc.exe'
    $code = "$Output.$PID.cs"
    # Aside, and moved into place once whole: what is half made is never run.
    $aside = "$Output.$PID.tmp"
    [IO.File]::WriteAllText($code, $source, (New-Object Text.UTF8Encoding $false))
    try {
        $said = & $compiler /nologo /target:exe /platform:x64 /optimize+ "/out:$aside" ($references | ForEach-Object { "/r:$_" }) $code 2>&1
        if ($LASTEXITCODE -ne 0) { throw ($said | Out-String) }
    } finally {
        Remove-Item -Force $code -ErrorAction SilentlyContinue
    }
    Move-Item -Force $aside $Output
} catch {
    $problem = $_.Exception
    while ($problem.InnerException) { $problem = $problem.InnerException }
    [Console]::Error.WriteLine($problem.Message)
    exit 1
}

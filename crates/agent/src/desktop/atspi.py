# Reads and works the desktop of a Linux account through AT-SPI, and prints what the guest's agent
# passes on to the host. Run in the account's session: python3 -c <this> <request as JSON>.
# A request is {"do": "tree" | "press" | "focus" | "set", ...}.
import json
import os
import sys

# What divides the parts of a key: no name has it.
SEPARATOR = "\x1f"
MAX_NODES = 6000
MAX_CHILDREN = 300
MAX_DEPTH = 40
MAX_TEXT = 400
STATES = ("ACTIVE", "FOCUSED", "SELECTED", "CHECKED", "PRESSED", "EXPANDED", "EDITABLE")
PRESSES = ("click", "press", "activate", "toggle", "jump", "open")
BACKDROPS = ("gjs", "xfdesktop", "desktop")


def fail(message, status=1):
    sys.stderr.write(message + "\n")
    sys.exit(status)


# The status that says it can't be done this way, which the host does as a person would.
UNSUPPORTED = 4


try:
    import gi

    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi, Gio, GLib
except (ImportError, ValueError):
    fail(
        "Reading what is on the screen takes two packages in the guest that this system doesn't have: "
        "python3-gi and gir1.2-atspi-2.0 (on Arch Linux: python-gobject and at-spi2-core)."
    )


def turn_accessibility_on():
    # Some applications only describe themselves once someone says that they listen.
    try:
        bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        setting = GLib.Variant("(ssv)", ("org.a11y.Status", "IsEnabled", GLib.Variant("b", True)))
        bus.call_sync(
            "org.a11y.Bus", "/org/a11y/bus", "org.freedesktop.DBus.Properties", "Set", setting, None,
            Gio.DBusCallFlags.NONE, 2000, None,
        )
    except Exception:
        pass


class Reader:
    def __init__(self):
        self.count = 0
        self.truncated = False
        self.notes = []
        # Under Wayland an application isn't told where its windows are.
        self.places = os.environ.get("XDG_SESSION_TYPE") != "wayland"

    def applications(self):
        desktop = Atspi.get_desktop(0)
        for index in range(desktop.get_child_count()):
            try:
                application = desktop.get_child_at_index(index)
                if application is None:
                    continue
                process = application.get_process_id()
            except Exception:
                self.truncated = True
                continue
            yield application, str(process) if process > 0 else "n%d" % index

    def is_active(self, application):
        try:
            for index in range(min(application.get_child_count(), 64)):
                window = application.get_child_at_index(index)
                if window is not None and window.get_state_set().contains(Atspi.StateType.ACTIVE):
                    return True
        except Exception:
            pass
        return False

    def describe(self, node, identifier, depth, level):
        states = node.get_state_set()
        if states is None or states.contains(Atspi.StateType.DEFUNCT):
            self.truncated = True
            return None
        if level > 1 and not states.contains(Atspi.StateType.SHOWING):
            return None
        if self.count >= MAX_NODES:
            self.truncated = True
            return None
        self.count += 1
        entry = {"role": node.get_role_name() or ""}
        name = node.get_name()
        if name:
            entry["name"] = name[:MAX_TEXT]
        accessible_id = self.accessible_id(node)
        if accessible_id:
            entry["identifier"] = accessible_id
        entry["id"] = self.key(node, identifier)
        description = node.get_description()
        if description:
            entry["description"] = description[:MAX_TEXT]
        value = self.value(node)
        if value not in (None, "", name):
            entry["value"] = value
        named = [state.lower() for state in STATES if states.contains(getattr(Atspi.StateType, state))]
        if self.has_actions(node) and not states.contains(Atspi.StateType.SENSITIVE):
            named.append("disabled")
        if named:
            entry["states"] = named
        bounds = self.bounds(node) if self.places else None
        if bounds:
            entry["bounds"] = bounds
        total = node.get_child_count()
        if total > MAX_CHILDREN or (depth <= 0 and total > 0):
            self.truncated = True
        children = []
        if depth > 0:
            for index in range(min(total, MAX_CHILDREN)):
                try:
                    child = node.get_child_at_index(index)
                    shown = self.describe(child, "%s/%d" % (identifier, index), depth - 1, level + 1) if child else None
                except Exception:
                    self.truncated = True
                    continue
                if shown is not None:
                    children.append(shown)
        if children:
            entry["children"] = children
        return entry

    def accessible_id(self, node):
        try:
            return node.get_accessible_id() or ""
        except Exception:
            return ""

    def key(self, node, path):
        """Where a part is, and what it is there: its role, its name and its identifier. A place
        can change hands under a window that opens or closes, so an action asks that what it
        finds there is the same, and never acts on whatever has taken that place."""
        return SEPARATOR.join([path, node.get_role_name() or "", (node.get_name() or "")[:64], self.accessible_id(node)])

    def value(self, node):
        try:
            text = node.get_text_iface()
            if text is not None:
                count = Atspi.Text.get_character_count(text)
                return Atspi.Text.get_text(text, 0, min(count, MAX_TEXT))
            value = node.get_value_iface()
            if value is not None:
                return str(Atspi.Value.get_current_value(value))
        except Exception:
            pass
        return None

    def has_actions(self, node):
        try:
            action = node.get_action_iface()
            return action is not None and action.get_n_actions() > 0
        except Exception:
            return False

    def bounds(self, node):
        try:
            component = node.get_component_iface()
            if component is None:
                return None
            box = component.get_extents(Atspi.CoordType.SCREEN)
        except Exception:
            return None
        return [box.x, box.y, box.width, box.height] if box.width > 0 and box.height > 0 else None

    def tree(self, only, front):
        found = list(self.applications())
        if only:
            found = [item for item in found if only.lower() in (item[0].get_name() or "").lower()]
        active = [item for item in found if self.is_active(item[0]) and (item[0].get_name() or "").lower() not in BACKDROPS]
        applications = []
        for application, identifier in found:
            deep = not front or not active or any(application is other[0] for other in active)
            before = self.truncated
            try:
                entry = self.describe(application, identifier, MAX_DEPTH if deep else 0, 0)
            except Exception:
                self.truncated = True
                continue
            if entry is None:
                continue
            if not deep:
                # Only told by its name: what it holds wasn't asked for.
                entry.pop("children", None)
                self.truncated = before
            if self.is_active(application):
                entry.setdefault("states", []).append("active")
            applications.append(entry)
        if not self.places:
            self.notes.append("This desktop is Wayland: it doesn't say where its parts are, so only the pixels do.")
        return {"applications": applications, "truncated": self.truncated, "notes": self.notes}

    def find(self, key):
        path, *said = str(key).split(SEPARATOR)
        first, *steps = path.split("/")
        gone = "Nothing on the screen has the id %s any more. Read the tree again." % path[:64]
        node = next((application for application, name in self.applications() if name == first), None)
        if node is None:
            fail(gone)
        for step in steps:
            if not step.isdigit() or int(step) >= node.get_child_count():
                fail(gone)
            node = node.get_child_at_index(int(step))
            if node is None:
                fail(gone)
        if len(said) == 3 and said != [node.get_role_name() or "", (node.get_name() or "")[:64], self.accessible_id(node)]:
            fail(gone)
        return node

    def act(self, request):
        node = self.find(request.get("key"))
        what = "The %s %s" % (node.get_role_name(), json.dumps((node.get_name() or "")[:64]))
        kind = request.get("do")
        if kind == "press":
            action = node.get_action_iface()
            names = [action.get_action_name(i) for i in range(action.get_n_actions())] if action else []
            choice = next((i for i, name in enumerate(names) if name and name.lower() in PRESSES), None)
            if choice is None and len(names) == 1:
                choice = 0
            if choice is None:
                fail("%s has nothing to press. %s" % (what, ("Its actions: " + ", ".join(names[:24])) if names else "It has no actions."))
            if not action.do_action(choice):
                fail("%s didn't take the press." % what)
        elif kind == "focus":
            component = node.get_component_iface()
            if component is None or not component.grab_focus():
                fail("%s can't be given the keyboard this way. Click on it instead." % what)
        elif kind == "set":
            text = request.get("text")
            if not isinstance(text, str):
                fail("There is no text to set.")
            editable = node.get_editable_text_iface()
            if editable is None:
                fail("%s doesn't take text this way." % what, UNSUPPORTED)
            component = node.get_component_iface()
            if component is not None:
                try:
                    component.grab_focus()
                except Exception:
                    pass
            if not editable.set_text_contents(text):
                fail("%s didn't take the text." % what)
            reader = node.get_text_iface()
            if reader is not None:
                held = Atspi.Text.get_text(reader, 0, Atspi.Text.get_character_count(reader))
                if held != text:
                    fail("%s didn't keep the text: it holds %s." % (what, json.dumps(held[:64])))
        else:
            fail("A part of the screen can be pressed, focused or set, not %s." % json.dumps(str(kind)[:32]))


def main():
    request = json.loads(sys.stdin.read())
    turn_accessibility_on()
    reader = Reader()
    if request.get("do") == "tree":
        sys.stdout.write(json.dumps(reader.tree(request.get("app"), request.get("front") is True)))
    else:
        reader.act(request)


try:
    main()
except SystemExit:
    raise
except Exception as problem:
    fail("The desktop didn't answer: %s" % (str(problem) or type(problem).__name__))

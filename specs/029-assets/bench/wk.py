# Run one harness suite in WebKitGTK 4.1 (the engine the Tauri app uses on Linux); print JSON.
import sys, json, gi
gi.require_version("Gtk", "3.0"); gi.require_version("WebKit2", "4.1")
from gi.repository import Gtk, WebKit2, GLib
url, harness = sys.argv[1], open(sys.argv[2]).read()
ucm = WebKit2.UserContentManager()
ucm.add_script(WebKit2.UserScript(harness, WebKit2.UserContentInjectedFrames.TOP_FRAME, WebKit2.UserScriptInjectionTime.START, None, None))
out = {}
def got(_m, res):
    out["r"] = res.get_js_value().to_string(); Gtk.main_quit()
ucm.connect("script-message-received::bench", got); ucm.register_script_message_handler("bench")
view = WebKit2.WebView.new_with_user_content_manager(ucm)
s = view.get_settings(); s.set_enable_write_console_messages_to_stdout(True); s.set_enable_developer_extras(True); s.set_hardware_acceleration_policy(WebKit2.HardwareAccelerationPolicy.ALWAYS if "--hw" in sys.argv else WebKit2.HardwareAccelerationPolicy.ON_DEMAND)
win = Gtk.Window(); win.set_default_size(1280, 800); win.add(view); win.show_all()
view.load_uri(url)
GLib.timeout_add_seconds(int(dict(a.split("=",1) for a in sys.argv[3:] if "=" in a).get("t","180")), lambda: (out.setdefault("r", '{"error":"timeout"}'), Gtk.main_quit()))
Gtk.main()
print(out["r"])

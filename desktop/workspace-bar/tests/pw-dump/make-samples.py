# Writes the pw-dump samples camera.test.gjs reads:
#   python3 desktop/workspace-bar/tests/pw-dump/make-samples.py desktop/workspace-bar/tests/pw-dump
# The object shapes and keys follow pw-dump 1.6.10 on the dev machine. Names,
# serials, hosts and pids are replaced, and params are left out (the classifier
# does not read them).
import json, sys
out = sys.argv[1]

def client(id_, name, binary, pid, socket="pipewire-0", extra=None):
    props = {
        "application.name": name,
        "application.process.binary": binary,
        "application.process.host": "host",
        "application.process.id": pid,
        "application.process.user": "user",
        "core.version": "1.6.10",
        "module.id": 2,
        "object.id": id_,
        "object.serial": id_,
        "pipewire.access": "unrestricted",
        "pipewire.access.effective": "unrestricted",
        "pipewire.protocol": "protocol-native",
        "pipewire.sec.gid": 1000,
        "pipewire.sec.pid": pid,
        "pipewire.sec.socket": socket,
        "pipewire.sec.uid": 1000,
    }
    props.update(extra or {})
    return {"id": id_, "type": "PipeWire:Interface:Client", "version": 3,
            "permissions": ["r", "w", "x", "m"],
            "info": {"change-mask": ["props"], "props": props}}

def node(id_, serial, client_id, media_class, name, state, n_in, n_out, extra=None):
    props = {"client.id": client_id, "media.class": media_class, "node.name": name,
             "object.id": id_, "object.serial": serial}
    props.update(extra or {})
    return {"id": id_, "type": "PipeWire:Interface:Node", "version": 3,
            "permissions": ["r", "w", "x", "m"],
            "info": {"max-input-ports": n_in and 64, "max-output-ports": n_out and 64,
                     "change-mask": ["input-ports", "output-ports", "state", "props", "params"],
                     "n-input-ports": n_in, "n-output-ports": n_out,
                     "state": state, "error": None, "props": props, "params": {}}}

def port(id_, node_id, direction, name):
    return {"id": id_, "type": "PipeWire:Interface:Port", "version": 3,
            "permissions": ["r", "w", "x", "m"],
            "info": {"direction": direction, "change-mask": ["props", "params"],
                     "props": {"format.dsp": "32 bit float RGBA", "node.id": node_id,
                               "object.id": id_, "port.direction": "out" if direction == "output" else "in",
                               "port.id": 0, "port.name": name},
                     "params": {}}}

def link(id_, client_id, out_node, out_port, in_node, in_port, state="active"):
    return {"id": id_, "type": "PipeWire:Interface:Link", "version": 3,
            "permissions": ["r", "x"],
            "info": {"output-node-id": out_node, "output-port-id": out_port,
                     "input-node-id": in_node, "input-port-id": in_port,
                     "change-mask": ["state", "format", "props"],
                     "state": state, "error": None, "format": {},
                     "props": {"client.id": client_id, "factory.id": 21,
                               "link.input.node": in_node, "link.input.port": in_port,
                               "link.output.node": out_node, "link.output.port": out_port,
                               "object.id": id_, "object.serial": id_ + 200}}}

wireplumber = client(33, "WirePlumber", "wireplumber", 1201, "pipewire-0-manager")
portal = client(40, "xdg-desktop-portal-wlr", "xdg-desktop-portal-wlr", 1453)
zen = client(100, "Zen", "zen", 2210, extra={
    "pipewire.access": "flatpak", "pipewire.access.effective": "flatpak",
    "pipewire.access.portal.app_id": "app.zen_browser.zen", "pipewire.client.access": "flatpak"})
camera = node(98, 107, 33, "Video/Source", "v4l2_input.pci-0000_02_00.0-usb-0_1.3_1.0", "suspended", 0, 1, {
    "device.api": "v4l2", "factory.name": "api.v4l2.source", "media.role": "Camera",
    "node.description": "USB Webcam (V4L2)", "node.nick": "USB Webcam", "object.path": "v4l2:/dev/video1"})
camera_port = port(99, 98, "output", "capture_1")
mic = node(48, 68, 33, "Audio/Source", "alsa_input.usb-Webcam-02.mono-fallback", "suspended", 0, 1)

# xdg-desktop-portal-wlr's stream: pw_stream_new("xdpw-stream-XXXXXX") with
# media.class Video/Source, as in xdpw 0.8.4's pipewire_screencast.c.
share = node(120, 260, 40, "Video/Source", "xdg-desktop-portal-wlr", "running", 0, 1, {
    "media.name": "xdpw-stream-k3j9qz", "node.driver": True, "stream.is-live": True})
share_port = port(121, 120, "output", "video_out")
# The browser's WebRTC consumer: an input video stream.
viewer = node(125, 266, 100, "Stream/Input/Video", "webrtc-consume-stream", "running", 1, 0, {
    "media.category": "Capture", "media.role": "Screen", "media.type": "Video",
    "stream.is-live": True, "target.object": "260"})
viewer_port = port(126, 125, "input", "input_0")
share_link = link(127, 33, 120, 121, 125, 126)

call = node(130, 270, 100, "Stream/Input/Video", "webrtc-consume-stream", "running", 1, 0, {
    "media.category": "Capture", "media.role": "Camera", "media.type": "Video"})
call_port = port(131, 130, "input", "input_0")
call_link = link(132, 33, 98, 99, 130, 131)
camera_running = json.loads(json.dumps(camera))
camera_running["info"]["state"] = "running"

def write(name, objects):
    with open(f"{out}/{name}", "w") as f:
        json.dump(objects, f, indent=2)
        f.write("\n")

write("screen-share.json", [wireplumber, portal, zen, camera, camera_port, mic,
                            share, share_port, viewer, viewer_port, share_link])
write("camera-call.json", [wireplumber, zen, camera_running, camera_port, mic,
                           call, call_port, call_link])

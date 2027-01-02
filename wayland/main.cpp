#include "candidate-panel.h"
#include "input-method-unstable-v1.h"
#include "input-method-unstable-v2.h"
#include "virtual-keyboard-unstable-v1.h"
#include <cstring>
#include <poll.h>
#include <unordered_set>
#include <utility>
#include <xkbcommon/xkbcommon.h>

namespace {
using Context = zwp_input_method_context_v1;
using Method = zwp_input_method_v2;
using Grab = zwp_input_method_keyboard_grab_v2;

// One display, first seat, one active text input.
wl_compositor *compositor;
wl_shm *shm;
wl_seat *seat;
zwp_input_panel_v1 *panel;
zwp_input_method_manager_v2 *manager;
zwp_virtual_keyboard_manager_v1 *keyboards;
uint32_t v1Name;
Context *context;
wl_keyboard *keyboard;
Method *method;
Grab *grab;
zwp_virtual_keyboard_v1 *forward;
GlintSession *session;
xkb_context *xkb;
xkb_state *state;
std::unordered_set<uint32_t> consumed;
uint32_t serial;
uint64_t previewDue;
bool failed;

uint64_t now() { return g_get_monotonic_time() / 1000; }
std::string take(char *value) {
    if (!value) return {};
    std::string result(value);
    glint_string_free(value);
    return result;
}

struct Popup : CandidatePanel {
    zwp_input_popup_surface_v2 *popup = nullptr;
    zwp_input_panel_surface_v1 *overlay = nullptr;
    void hide() {
        if (popup) zwp_input_popup_surface_v2_destroy(std::exchange(popup, nullptr));
        if (overlay) zwp_input_panel_surface_v1_destroy(std::exchange(overlay, nullptr));
        if (window_) wl_surface_destroy(std::exchange(window_, nullptr));
    }
    void update() {
        int count = glint_session_candidate_count(session);
        bool preview = glint_session_classify(session) == GLINT_CLASS_COMPOSING;
        if (preview) count = std::min(count, glint_session_preview_count(session));
        if (!count || !compositor || !shm || (!method && !panel)) return hide();
        if (!window_) {
            shm_ = shm;
            window_ = wl_compositor_create_surface(compositor);
            auto *empty = wl_compositor_create_region(compositor);
            wl_surface_set_input_region(window_, empty);
            wl_region_destroy(empty);
            if (method) {
                popup = zwp_input_method_v2_get_input_popup_surface(method, window_);
                static const zwp_input_popup_surface_v2_listener listener = {
                    [](void *, zwp_input_popup_surface_v2 *, int32_t, int32_t, int32_t, int32_t) {}};
                zwp_input_popup_surface_v2_add_listener(popup, &listener, nullptr);
            } else {
                overlay = zwp_input_panel_v1_get_input_panel_surface(panel, window_);
                zwp_input_panel_surface_v1_set_overlay_panel(overlay);
            }
        }
        std::vector<std::string> rows;
        for (int i = 0; i < count; ++i)
            rows.push_back(take(glint_session_candidate_surface(session, i)));
        render(rows, preview ? -1 : int(glint_session_selected_index(session)), 36, 0);
    }
} ui;

std::string lastText;
int lastCursor = -1;
void publish() {
    auto commit = take(glint_session_take_commit(session));
    auto text = take(glint_session_preedit(session));
    int cursor = glint_session_preedit_cursor(session);
    ui.update();
    if (commit.empty() && text == lastText && cursor == lastCursor) return;
    lastText = text;
    lastCursor = cursor;
    if (context) {
        if (!commit.empty()) zwp_input_method_context_v1_commit_string(context, serial, commit.c_str());
        zwp_input_method_context_v1_preedit_cursor(context, cursor);
        zwp_input_method_context_v1_preedit_string(context, serial, text.c_str(), text.c_str());
    } else {
        if (!commit.empty()) zwp_input_method_v2_commit_string(method, commit.c_str());
        zwp_input_method_v2_set_preedit_string(method, text.c_str(), cursor, cursor);
        zwp_input_method_v2_commit(method, serial);
    }
}

template <class K> void keymap(void *, K *, uint32_t format, int fd, uint32_t size) {
    xkb_state_unref(std::exchange(state, nullptr));
    void *data = mmap(nullptr, size, PROT_READ, MAP_PRIVATE, fd, 0);
    if (data != MAP_FAILED) {
        if (format == WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1 && size > 1) {
            auto *map =
                xkb_keymap_new_from_buffer(xkb, static_cast<char *>(data), size - 1,
                                           XKB_KEYMAP_FORMAT_TEXT_V1, XKB_KEYMAP_COMPILE_NO_FLAGS);
            if (map) {
                state = xkb_state_new(map);
                xkb_keymap_unref(map);
                if (forward) zwp_virtual_keyboard_v1_keymap(forward, format, fd, size);
            }
        }
        munmap(data, size);
    }
    close(fd);
    if (!state) failed = true;
}

template <class K>
void modifiers(void *, K *, uint32_t seq, uint32_t depressed, uint32_t latched, uint32_t locked,
               uint32_t group) {
    if (!state) return;
    xkb_state_update_mask(state, depressed, latched, locked, 0, 0, group);
    if (context)
        zwp_input_method_context_v1_modifiers(context, seq, depressed, latched, locked, group);
    else
        zwp_virtual_keyboard_v1_modifiers(forward, depressed, latched, locked, group);
}

std::string keyName(xkb_keysym_t sym) {
    switch (sym) {
    case XKB_KEY_space:
        return "space";
    case XKB_KEY_Return:
    case XKB_KEY_KP_Enter:
        return "enter";
    case XKB_KEY_Escape:
        return "escape";
    case XKB_KEY_BackSpace:
        return "backspace";
    case XKB_KEY_ISO_Left_Tab:
    case XKB_KEY_Tab:
        return "tab";
    case XKB_KEY_Left:
        return "left";
    case XKB_KEY_Right:
        return "right";
    case XKB_KEY_Up:
        return "up";
    case XKB_KEY_Down:
        return "down";
    case XKB_KEY_Home:
        return "home";
    case XKB_KEY_End:
        return "end";
    case XKB_KEY_Delete:
        return "delete";
    default:
        return sym > 32 && sym < 127 ? std::string(1, char(sym)) : "";
    }
}

template <class K> void key(void *, K *, uint32_t seq, uint32_t time, uint32_t code, uint32_t pressed) {
    if (!state) return;
    if (!pressed && consumed.erase(code)) return;
    if (pressed && glint_session_classify(session) != GLINT_CLASS_PROTECTED) {
        auto name = keyName(xkb_state_key_get_one_sym(state, code + 8));
        auto mod = [](const char *name, unsigned flag) {
            return xkb_state_mod_name_is_active(state, name, XKB_STATE_MODS_EFFECTIVE) > 0 ? flag : 0;
        };
        unsigned mods = mod(XKB_MOD_NAME_SHIFT, GLINT_MOD_SHIFT) |
                        mod(XKB_MOD_NAME_CTRL, GLINT_MOD_CTRL) | mod(XKB_MOD_NAME_ALT, GLINT_MOD_ALT) |
                        mod(XKB_MOD_NAME_LOGO, GLINT_MOD_SUPER);
        if (!name.empty() &&
            glint_session_key(session, name.c_str(), mods, now()) == GLINT_KEY_HANDLED) {
            consumed.insert(code);
            publish();
            bool edit = name.size() == 1 || name == "backspace" || name == "delete";
            previewDue = edit && glint_session_preview_count(session) > 0
                             ? now() + glint_session_preview_delay_ms(session)
                             : 0;
            return;
        }
    }
    if (context)
        zwp_input_method_context_v1_key(context, seq, time, code, pressed);
    else
        zwp_virtual_keyboard_v1_key(forward, time, code, pressed);
}

const zwp_input_method_keyboard_grab_v2_listener grabEvents = {keymap, key, modifiers,
                                                               [](void *, Grab *, int32_t, int32_t) {}};
const wl_keyboard_listener keyboardEvents = {
    keymap,
    [](void *, wl_keyboard *, uint32_t, wl_surface *, wl_array *) {},
    [](void *, wl_keyboard *, uint32_t, wl_surface *) {},
    key,
    modifiers,
    [](void *, wl_keyboard *, int32_t, int32_t) {}};

void reset() {
    lastText.clear();
    lastCursor = -1;
    ui.hide();
    previewDue = 0;
    glint_session_set_protected(session, 1);
    glint_session_set_context(session, "");
}
void deactivate() {
    reset();
    consumed.clear();
    if (grab) zwp_input_method_keyboard_grab_v2_release(std::exchange(grab, nullptr));
    if (forward) zwp_virtual_keyboard_v1_destroy(std::exchange(forward, nullptr));
    if (keyboard) wl_keyboard_destroy(std::exchange(keyboard, nullptr));
    if (context) zwp_input_method_context_v1_destroy(std::exchange(context, nullptr));
}

// v2 state is double-buffered until done. v1 applies each event immediately.
struct Field {
    bool active = false, sensitive = false, fresh = false;
    std::string left;
    void apply() {
        if (sensitive) {
            left.clear();
            reset();
        } else {
            glint_session_set_protected(session, 0);
            glint_session_set_context(session, left.c_str());
            if (!glint_session_candidate_count(session)) ui.hide();
        }
    }
} pending;
template <class T> void surrounding(void *, T *, const char *text, uint32_t cursor, uint32_t) {
    pending.left = std::string(text).substr(0, cursor);
    if (context) pending.apply();
}
template <class T> void content(void *, T *, uint32_t hints, uint32_t purpose) {
    // Hidden/sensitive, password, and text-input-v3 PIN.
    pending.sensitive = (hints & 0xc0) || purpose == 8 || (method && purpose == 9);
    if (context) pending.apply();
}

const zwp_input_method_context_v1_listener contextEvents = {
    surrounding,
    [](void *, Context *) {
        reset();
        pending.left.clear();
        pending.apply();
    },
    content,
    [](void *, Context *, uint32_t, uint32_t) {},
    [](void *, Context *, uint32_t value) { serial = value; },
    [](void *, Context *, const char *) {}};
const zwp_input_method_v1_listener v1Events = {
    [](void *, zwp_input_method_v1 *, Context *input) {
        deactivate();
        pending = {};
        pending.apply();
        serial = 0;
        context = input;
        zwp_input_method_context_v1_add_listener(input, &contextEvents, nullptr);
        keyboard = zwp_input_method_context_v1_grab_keyboard(input);
        wl_keyboard_add_listener(keyboard, &keyboardEvents, nullptr);
    },
    [](void *, zwp_input_method_v1 *, Context *) {
        pending = {};
        deactivate();
    }};

const zwp_input_method_v2_listener v2Events = {
    [](void *, Method *) {
        pending = {};
        pending.active = pending.fresh = true;
    },
    [](void *, Method *) { pending = {}; },
    surrounding,
    [](void *, Method *, uint32_t) {},
    content,
    [](void *, Method *input) {
        ++serial;
        if (!pending.active) return deactivate();
        if (pending.fresh) {
            reset();
            pending.fresh = false;
        }
        if (!grab) {
            forward = zwp_virtual_keyboard_manager_v1_create_virtual_keyboard(keyboards, seat);
            grab = zwp_input_method_v2_grab_keyboard(input);
            zwp_input_method_keyboard_grab_v2_add_listener(grab, &grabEvents, nullptr);
        }
        pending.apply();
    },
    [](void *, Method *) {
        fputs("Wayland input method unavailable (already in use?)\n", stderr);
        failed = true;
    }};

void global(void *, wl_registry *registry, uint32_t id, const char *name, uint32_t) {
    auto bind = [&](auto *&obj, const wl_interface &type) {
        if (!obj && !strcmp(name, type.name))
            obj = static_cast<std::remove_reference_t<decltype(obj)>>(
                wl_registry_bind(registry, id, &type, 1));
    };
    bind(compositor, wl_compositor_interface);
    bind(shm, wl_shm_interface);
    bind(seat, wl_seat_interface);
    bind(panel, zwp_input_panel_v1_interface);
    bind(manager, zwp_input_method_manager_v2_interface);
    bind(keyboards, zwp_virtual_keyboard_manager_v1_interface);
    if (!strcmp(name, zwp_input_method_v1_interface.name)) v1Name = id;
}
} // namespace

int main() {
    auto *display = wl_display_connect(nullptr);
    if (!display) {
        perror("Wayland");
        return 1;
    }
    auto *registry = wl_display_get_registry(display);
    static const wl_registry_listener events = {global, [](void *, wl_registry *, uint32_t) {}};
    wl_registry_add_listener(registry, &events, nullptr);
    if (wl_display_roundtrip(display) < 0) return 1;
    if (manager && keyboards && seat) {
        method = zwp_input_method_manager_v2_get_input_method(manager, seat);
        zwp_input_method_v2_add_listener(method, &v2Events, nullptr);
    } else if (v1Name) {
        auto *input = static_cast<zwp_input_method_v1 *>(
            wl_registry_bind(registry, v1Name, &zwp_input_method_v1_interface, 1));
        zwp_input_method_v1_add_listener(input, &v1Events, nullptr);
    } else {
        fputs("Need input-method-v1 or input-method-v2 with virtual-keyboard-v1\n", stderr);
        return 1;
    }
    session = glint_session_new(getenv("GLINT_IME_CONFIG"));
    xkb = xkb_context_new(XKB_CONTEXT_NO_FLAGS);
    if (!session || !xkb) return 1;
    ui.theme(take(glint_session_theme_id(session)));
    pollfd fd{wl_display_get_fd(display), POLLIN, 0};
    while (!failed) {
        if (previewDue && now() >= previewDue) {
            previewDue = 0;
            glint_session_preview(session, now());
        }
        int result = glint_session_poll(session, now());
        if ((context || grab) && result > 0 &&
            (result & (GLINT_EVENT_CANDIDATES | GLINT_EVENT_FALLBACK | GLINT_EVENT_COMMIT)))
            publish();
        int timeout = previewDue || glint_session_has_pending_work(session) ? 8 : -1;
        fd.events = POLLIN;
        if (wl_display_flush(display) < 0) {
            if (errno != EAGAIN) break;
            fd.events |= POLLOUT;
        }
        if (poll(&fd, 1, timeout) < 0 && errno != EINTR) break;
        if (fd.revents & (POLLERR | POLLHUP | POLLNVAL)) break;
        if ((fd.revents & POLLIN) && wl_display_dispatch(display) < 0) break;
    }
    glint_session_free(session);
    xkb_state_unref(state);
    xkb_context_unref(xkb);
    wl_display_disconnect(display);
    return 1;
}

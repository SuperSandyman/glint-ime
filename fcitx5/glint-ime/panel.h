#pragma once

#include "../../wayland/candidate-panel.h"
#include <sys/mman.h>
#include <unistd.h>
#include <wayland_public.h>
#include "input-method.h"

// Use the existing input-method connection. Only the compositor knows the
// global caret position. Other frontends keep Fcitx's normal input panel.
class GlintPanel : public CandidatePanel {
    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::WaylandConnectionCreated>> created_;
    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::WaylandConnectionClosed>> closed_;
    wl_display *display_ = nullptr;
    fcitx::FocusGroup *group_ = nullptr;
    wl_registry *registry_ = nullptr;
    wl_compositor *compositor_ = nullptr;
    zwp_input_panel_v1 *panel_ = nullptr;
    zwp_input_panel_surface_v1 *role_ = nullptr;
    fcitx::InputContext *owner_ = nullptr;
    void disconnect() {
        if (owner_) hide(owner_);
        if (panel_) zwp_input_panel_v1_destroy(std::exchange(panel_, nullptr));
        if (shm_) wl_shm_destroy(std::exchange(shm_, nullptr));
        if (compositor_) wl_compositor_destroy(std::exchange(compositor_, nullptr));
        if (registry_) wl_registry_destroy(std::exchange(registry_, nullptr));
        display_ = nullptr;
        group_ = nullptr;
    }

    static void global(void *data, wl_registry *registry, uint32_t name, const char *iface, uint32_t) {
        auto &p = *static_cast<GlintPanel *>(data);
        auto bind = [&](auto *&object, const wl_interface &type) {
            if (object || std::strcmp(iface, type.name)) return false;
            object = static_cast<std::remove_reference_t<decltype(object)>>(wl_registry_bind(registry, name, &type, 1));
            return true;
        };
        bind(p.compositor_, wl_compositor_interface);
        bind(p.shm_, wl_shm_interface);
        bind(p.panel_, zwp_input_panel_v1_interface);
    }

public:
    void init(fcitx::AddonInstance *wayland) {
        if (!wayland) return;
        created_ = wayland->call<fcitx::IWaylandModule::addConnectionCreatedCallback>(
            [this](const std::string &, wl_display *display, fcitx::FocusGroup *group) {
                attach(display, group);
            });
        closed_ = wayland->call<fcitx::IWaylandModule::addConnectionClosedCallback>(
            [this](const std::string &, wl_display *display) {
                if (display == display_) disconnect();
            });
    }
    void attach(wl_display *display, fcitx::FocusGroup *group) {
        if (display_) return;
        display_ = display;
        group_ = group;
        static const wl_registry_listener listener = {global, [](void *, wl_registry *, uint32_t) {}};
        registry_ = wl_display_get_registry(display);
        wl_registry_add_listener(registry_, &listener, this);
    }
    ~GlintPanel() { disconnect(); }
    void hide(fcitx::InputContext *ic) {
        if (!owner_ || owner_ != ic) return;
        owner_=nullptr;
        rows_.clear();
        zwp_input_panel_surface_v1_destroy(std::exchange(role_, nullptr));
        wl_surface_destroy(std::exchange(window_, nullptr));
    }
    void frame(fcitx::InputContext *ic, double alpha) {
        if (ic == owner_ && alpha_ != alpha) {
            alpha_=alpha;
            paint();
        }
    }
    bool show(fcitx::InputContext *ic, const std::vector<std::string> &items,
              int selected, double alpha) {
        const auto &rect = ic->cursorRect();
        if (!ic->hasFocus() || !panel_ || !shm_ || !compositor_ || ic->focusGroup() != group_ ||
            ic->frontendName() != "wayland" ||
            ic->capabilityFlags().test(fcitx::CapabilityFlag::ClientSideInputPanel)) return false;
        if (!window_) {
            window_ = wl_compositor_create_surface(compositor_);
            // ClassicUI receives pointer events for every surface on this
            // connection and assumes each has an Fcitx WlSurface wrapper.
            // Keep this raw surface out of hit testing from its first commit.
            auto *empty = wl_compositor_create_region(compositor_);
            wl_surface_set_input_region(window_, empty);
            wl_region_destroy(empty);
            role_ = zwp_input_panel_v1_get_input_panel_surface(panel_, window_);
            zwp_input_panel_surface_v1_set_overlay_panel(role_);
        }
        owner_=ic;
        return render(items,selected,rect.height()+10,alpha);
    }
};

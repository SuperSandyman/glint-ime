#pragma once

#include <pango/pangocairo.h>
#include <sys/mman.h>
#include <unistd.h>
#include <wayland_public.h>
#include "input-method.h"

// Use the existing input-method connection. Only the compositor knows the
// global caret position. Other frontends keep Fcitx's normal input panel.
class GlintPanel {
    using Color = uint32_t;
    Color background_, foreground_, selection_, text_, border_, accent_;
    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::WaylandConnectionCreated>> created_;
    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::WaylandConnectionClosed>> closed_;
    wl_display *display_ = nullptr;
    fcitx::FocusGroup *group_ = nullptr;
    wl_registry *registry_ = nullptr;
    wl_compositor *compositor_ = nullptr;
    wl_shm *shm_ = nullptr;
    zwp_input_panel_v1 *panel_ = nullptr;
    wl_surface *window_ = nullptr;
    zwp_input_panel_surface_v1 *role_ = nullptr;
    wl_seat *seat_ = nullptr;
    wl_pointer *pointer_ = nullptr;
    int row_ = -1;
    fcitx::InputContext *owner_ = nullptr;
    std::function<void(int)> select_;
    std::vector<std::string> rows_;
    std::string hint_;
    int selected_ = -1, width_ = 0, height_ = 0, rowHeight_ = 0;
    double alpha_ = 0;


    void disconnect() {
        if (owner_) hide(owner_);
        if (pointer_) wl_pointer_destroy(std::exchange(pointer_, nullptr));
        if (seat_) wl_seat_destroy(std::exchange(seat_, nullptr));
        if (panel_) zwp_input_panel_v1_destroy(std::exchange(panel_, nullptr));
        if (shm_) wl_shm_destroy(std::exchange(shm_, nullptr));
        if (compositor_) wl_compositor_destroy(std::exchange(compositor_, nullptr));
        if (registry_) wl_registry_destroy(std::exchange(registry_, nullptr));
        display_ = nullptr;
        group_ = nullptr;
    }

    void pointer(bool enabled) {
        if (!enabled && pointer_) wl_pointer_destroy(std::exchange(pointer_, nullptr));
        if (!enabled || pointer_) return;
        static const wl_pointer_listener events = {
            .enter = [](void *data, wl_pointer *, uint32_t, wl_surface *s, wl_fixed_t, wl_fixed_t y) {
                auto &p = *static_cast<GlintPanel *>(data);
                p.row_ = s == p.window_ ? wl_fixed_to_int(y) / p.rowHeight_ - 1 : -1;
            },
            .leave = [](void *data, wl_pointer *, uint32_t, wl_surface *) {
                static_cast<GlintPanel *>(data)->row_ = -1;
            },
            .motion = [](void *data, wl_pointer *, uint32_t, wl_fixed_t, wl_fixed_t y) {
                auto &p = *static_cast<GlintPanel *>(data);
                if (p.owner_) p.row_ = wl_fixed_to_int(y) / p.rowHeight_ - 1;
            },
            .button = [](void *data, wl_pointer *, uint32_t, uint32_t, uint32_t button, uint32_t state) {
                auto &p = *static_cast<GlintPanel *>(data);
                if (button == 0x110 && state == WL_POINTER_BUTTON_STATE_PRESSED &&
                    p.row_ >= 0 && p.row_ < int(p.rows_.size())) {
                    auto select = p.select_;
                    select(p.row_);
                }
            },
            .axis = [](void *, wl_pointer *, uint32_t, uint32_t, wl_fixed_t) {},
        };
        pointer_ = wl_seat_get_pointer(seat_);
        wl_pointer_add_listener(pointer_, &events, this);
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
        if (bind(p.seat_, wl_seat_interface)) {
            static const wl_seat_listener caps = {
                .capabilities = [](void *data, wl_seat *, uint32_t flags) {
                    static_cast<GlintPanel *>(data)->pointer(flags & WL_SEAT_CAPABILITY_POINTER);
                },
            };
            wl_seat_add_listener(p.seat_, &caps, data);
        }
    }

    static void color(cairo_t *cr, Color c, double alpha = 1) {
        cairo_set_source_rgba(cr, (c >> 16) / 255., ((c >> 8) & 255) / 255., (c & 255) / 255., alpha);
    }

    bool paint() {
        const int stride = width_ * 4, size = stride * height_;
        int fd = memfd_create("glint-panel", MFD_CLOEXEC);
        if (fd < 0) return false;
        if (ftruncate(fd, size)) { close(fd); return false; }
        auto *pixels = static_cast<unsigned char *>(mmap(nullptr, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0));
        if (pixels == MAP_FAILED) { close(fd); return false; }
        auto *pool = wl_shm_create_pool(shm_, fd, size);
        close(fd);
        auto *buffer = wl_shm_pool_create_buffer(pool, 0, width_, height_, stride, WL_SHM_FORMAT_ARGB8888);
        wl_shm_pool_destroy(pool);
        auto *surface = cairo_image_surface_create_for_data(pixels, CAIRO_FORMAT_ARGB32, width_, height_, stride);
        auto *cr = cairo_create(surface);
        cairo_push_group(cr);
        color(cr, background_);
        cairo_paint(cr);
        color(cr, border_);
        cairo_rectangle(cr, .5, .5, width_-1, height_-1);
        cairo_stroke(cr);
        auto *layout = pango_cairo_create_layout(cr);
        auto *font = pango_font_description_from_string("Sans");
        pango_font_description_set_absolute_size(font, rowHeight_ * .53 * PANGO_SCALE);
        pango_layout_set_font_description(layout, font);
        pango_font_description_free(font);
        pango_layout_set_width(layout, (width_ - 24) * PANGO_SCALE);
        pango_layout_set_ellipsize(layout, PANGO_ELLIPSIZE_MIDDLE);
        pango_layout_set_single_paragraph_mode(layout, true);
        for (int i = -1; i < int(rows_.size()); ++i) {
            int y = (i+1)*rowHeight_;
            bool active = i >= 0 && i == selected_;
            if (active) {
                color(cr, selection_);
                cairo_rectangle(cr, 4, y, width_-8, rowHeight_);
                cairo_fill(cr);
                color(cr, foreground_, alpha_);
                cairo_rectangle(cr, 4, y, width_-8, rowHeight_);
                cairo_fill(cr);
            }
            color(cr, active ? text_ : foreground_);
            pango_layout_set_text(layout, i < 0 ? hint_.c_str() : rows_[i].c_str(), -1);
            int h;
            pango_layout_get_pixel_size(layout, nullptr, &h);
            cairo_move_to(cr, 12, y + (rowHeight_-h)/2.);
            pango_cairo_show_layout(cr, layout);
        }
        color(cr, accent_);
        cairo_rectangle(cr, 5, rowHeight_-2, width_-10, 2);
        cairo_fill(cr);
        g_object_unref(layout);
        cairo_pop_group_to_source(cr);
        cairo_paint(cr);
        cairo_destroy(cr);
        cairo_surface_destroy(surface);
        munmap(pixels, size);
        wl_surface_attach(window_, buffer, 0, 0);
        wl_surface_damage(window_, 0, 0, width_, height_);
        wl_surface_commit(window_);
        // One immutable allocation per frame. The compositor retains its mapping.
        wl_buffer_destroy(buffer);
        return true;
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
    void theme(const std::string &id) {
        auto get = [&](const char *role) {
            char *hex = glint_theme_color(id.c_str(), role);
            Color c = hex && *hex == '#' ? std::strtoul(hex+1, nullptr, 16) : 0;
            if (hex) glint_string_free(hex);
            return c;
        };
        background_=get("background"); foreground_=get("foreground");
        selection_=get("selection"); text_=get("selection_text");
        border_=get("border"); accent_=get("accent");
    }
    void hide(fcitx::InputContext *ic) {
        if (!owner_ || owner_ != ic) return;
        owner_=nullptr;
        select_={};
        rows_.clear();
        row_ = -1;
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
              const std::string &hint, int selected, double alpha, std::function<void(int)> select) {
        const auto &rect = ic->cursorRect();
        if (!ic->hasFocus() || !panel_ || !shm_ || !compositor_ || ic->focusGroup() != group_ ||
            ic->frontendName() != "wayland" ||
            ic->capabilityFlags().test(fcitx::CapabilityFlag::ClientSideInputPanel)) return false;
        if (!window_) {
            window_ = wl_compositor_create_surface(compositor_);
            role_ = zwp_input_panel_v1_get_input_panel_surface(panel_, window_);
            zwp_input_panel_surface_v1_set_overlay_panel(role_);
        }
        owner_=ic;
        hint_=hint;
        selected_=selected;
        alpha_=alpha;
        rowHeight_=std::clamp(rect.height()+10, 30, 56);
        int first=std::max(0,selected)/8*8;
        select_=[first, select](int i){ select(i+first); };
        rows_.clear();
        int chars=10;
        for (int i=first; i<int(items.size()) && i<first+8; ++i) {
            rows_.push_back((selected<0 ? "" : std::to_string(i+1)+". ")+items[i]);
            chars=std::max(chars, int(g_utf8_strlen(rows_.back().c_str(), -1)));
        }
        selected_-=first;
        width_=std::min(chars*rowHeight_*3/5+24, 640);
        height_=(rows_.size()+1)*rowHeight_+5;
        return paint();
    }
};

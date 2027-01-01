#pragma once

#include <cairo-xcb.h>
#include <pango/pangocairo.h>
#include <xcb/xcb.h>

// Only for clients with root-window caret coordinates. A Wayland surface's
// relative rectangle must never be interpreted as an X11 screen position.
class GlintPanel {
    using Color = uint32_t;
    Color background_, foreground_, selection_, text_, border_, accent_;
    xcb_connection_t *conn_ = nullptr;
    xcb_screen_t *screen_ = nullptr;
    xcb_visualtype_t *visual_ = nullptr;
    xcb_window_t window_ = 0;
    std::unique_ptr<fcitx::EventSourceIO> watch_;
    fcitx::InputContext *owner_ = nullptr;
    std::function<void(int)> select_;
    std::vector<std::string> rows_;
    std::string hint_;
    int selected_ = -1, width_ = 0, height_ = 0, rowHeight_ = 0;
    double alpha_ = 0;

    bool connect(fcitx::EventLoop &loop) {
        if (conn_) return window_ && !xcb_connection_has_error(conn_);
        int index = 0;
        conn_ = xcb_connect(nullptr, &index);
        if (!conn_ || xcb_connection_has_error(conn_)) return false;
        auto screens = xcb_setup_roots_iterator(xcb_get_setup(conn_));
        while (index-- && screens.rem) xcb_screen_next(&screens);
        if (!screens.rem) return false;
        screen_ = screens.data;
        for (auto d = xcb_screen_allowed_depths_iterator(screen_); d.rem; xcb_depth_next(&d)) {
            for (auto v = xcb_depth_visuals_iterator(d.data); v.rem; xcb_visualtype_next(&v)) {
                if (v.data->visual_id == screen_->root_visual) visual_ = v.data;
            }
        }
        if (!visual_) return false;
        window_ = xcb_generate_id(conn_);
        const uint32_t attrs[] = {1, XCB_EVENT_MASK_EXPOSURE | XCB_EVENT_MASK_BUTTON_PRESS};
        xcb_create_window(conn_, screen_->root_depth, window_, screen_->root, 0, 0, 1, 1, 0,
                          XCB_WINDOW_CLASS_INPUT_OUTPUT, screen_->root_visual,
                          XCB_CW_OVERRIDE_REDIRECT | XCB_CW_EVENT_MASK, attrs);
        watch_ = loop.addIOEvent(xcb_get_file_descriptor(conn_), fcitx::IOEventFlag::In,
            [this](auto *, int, auto) {
                while (auto *event = xcb_poll_for_event(conn_)) {
                    const auto type = event->response_type & 127;
                    if (owner_ && type == XCB_EXPOSE) paint();
                    if (owner_ && type == XCB_BUTTON_PRESS && select_) {
                        auto *press = reinterpret_cast<xcb_button_press_event_t *>(event);
                        int i = press->event_y / rowHeight_ - 1;
                        if (press->detail == 1 && i >= 0 && i < int(rows_.size())) {
                            auto click = select_;
                            click(i);
                        }
                    }
                    free(event);
                }
                return !xcb_connection_has_error(conn_);
            });
        return true;
    }

    static void color(cairo_t *cr, Color c, double alpha = 1) {
        cairo_set_source_rgba(cr, (c >> 16) / 255., ((c >> 8) & 255) / 255., (c & 255) / 255., alpha);
    }

    void paint() {
        auto *surface = cairo_xcb_surface_create(conn_, window_, visual_, width_, height_);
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
        xcb_flush(conn_);
    }

public:
    ~GlintPanel() {
        watch_.reset();
        if (conn_) xcb_disconnect(conn_);
    }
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
        xcb_unmap_window(conn_,window_);
        xcb_flush(conn_);
    }
    void frame(fcitx::InputContext *ic, double alpha) {
        if (ic == owner_ && alpha_ != alpha) {
            alpha_=alpha;
            paint();
        }
    }
    bool show(fcitx::EventLoop &loop, fcitx::InputContext *ic, const std::vector<std::string> &items,
              const std::string &hint, int selected, double alpha, std::function<void(int)> select) {
        const auto &rect = ic->cursorRect();
        if (!ic->hasFocus() || !std::getenv("DISPLAY") || !ic->display().starts_with("x11:") ||
            ic->capabilityFlags().test(fcitx::CapabilityFlag::RelativeRect) ||
            ic->capabilityFlags().test(fcitx::CapabilityFlag::ClientSideInputPanel) ||
            rect.height() <= 0 || !connect(loop)) return false;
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
        width_=std::min({chars*rowHeight_*3/5+24, 640, int(screen_->width_in_pixels)});
        height_=(rows_.size()+1)*rowHeight_+5;
        int x=std::clamp(rect.left(),0,screen_->width_in_pixels-width_);
        int y=rect.bottom()+4;
        if (y+height_>screen_->height_in_pixels) y=std::max(0,rect.top()-height_-4);
        uint32_t geometry[]={uint32_t(x),uint32_t(y),uint32_t(width_),uint32_t(height_),XCB_STACK_MODE_ABOVE};
        xcb_configure_window(conn_,window_,XCB_CONFIG_WINDOW_X|XCB_CONFIG_WINDOW_Y|
            XCB_CONFIG_WINDOW_WIDTH|XCB_CONFIG_WINDOW_HEIGHT|XCB_CONFIG_WINDOW_STACK_MODE,geometry);
        xcb_map_window(conn_,window_);
        paint();
        return true;
    }
};

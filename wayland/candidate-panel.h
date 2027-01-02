#pragma once
#include "glint.h"
#include <algorithm>
#include <cstdlib>
#include <fstream>
#include <pango/pangocairo.h>
#include <string>
#include <sys/mman.h>
#include <unistd.h>
#include <unordered_map>
#include <vector>
#include <wayland-client.h>

class CandidatePanel {
  protected:
    using Color = uint32_t;
    static constexpr int shadow = 8, padding = 6, gap = 2;
    Color background_, foreground_, accent_;
    bool dark_;
    wl_shm *shm_ = nullptr;
    wl_surface *window_ = nullptr;
    std::unordered_map<std::string, std::string> meanings_;
    int first_ = 0;
    std::vector<std::string> rows_;
    std::string hint_;
    int selected_ = -1, width_ = 0, height_ = 0, rowHeight_ = 0;
    double alpha_ = 0;

    static void color(cairo_t *cr, Color c, double alpha = 1) {
        cairo_set_source_rgba(cr, (c >> 16) / 255., ((c >> 8) & 255) / 255., (c & 255) / 255., alpha);
    }

    bool paint() {
        const int stride = width_ * 4, size = stride * height_;
        int fd = memfd_create("glint-panel", MFD_CLOEXEC);
        if (fd < 0) return false;
        if (ftruncate(fd, size)) {
            close(fd);
            return false;
        }
        auto *pixels = static_cast<unsigned char *>(
            mmap(nullptr, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0));
        if (pixels == MAP_FAILED) {
            close(fd);
            return false;
        }
        auto *pool = wl_shm_create_pool(shm_, fd, size);
        close(fd);
        auto *buffer =
            wl_shm_pool_create_buffer(pool, 0, width_, height_, stride, WL_SHM_FORMAT_ARGB8888);
        wl_shm_pool_destroy(pool);
        auto *surface =
            cairo_image_surface_create_for_data(pixels, CAIRO_FORMAT_ARGB32, width_, height_, stride);
        auto *cr = cairo_create(surface);

        draw(cr);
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

    void draw(cairo_t *cr) {
        auto box = [&](double x, double y, double w, double h, double r) {
            cairo_new_sub_path(cr);
            cairo_arc(cr, x + w - r, y + r, r, -G_PI_2, 0);
            cairo_arc(cr, x + w - r, y + h - r, r, 0, G_PI_2);
            cairo_arc(cr, x + r, y + h - r, r, G_PI_2, G_PI);
            cairo_arc(cr, x + r, y + r, r, G_PI, 3 * G_PI_2);
            cairo_close_path(cr);
        };
        // Leave room in the transparent buffer for a soft, offset shadow.
        const int w = width_ - shadow * 2, h = height_ - shadow * 2;
        cairo_save(cr);
        cairo_translate(cr, shadow, shadow - 3);
        for (int spread = shadow; spread > 0; --spread) {
            box(-spread, 3 - spread, w + spread * 2, h + spread * 2, 12 + spread);
            color(cr, 0, (dark_ ? .009 : .005) * (shadow + 1 - spread));
            cairo_fill(cr);
        }
        box(.5, .5, w - 1, h - 1, 12);
        color(cr, background_);
        cairo_fill_preserve(cr);
        auto *surface = cairo_pattern_create_linear(0, 0, 0, h);
        cairo_pattern_add_color_stop_rgba(surface, 0, 1, 1, 1, dark_ ? .055 : .26);
        cairo_pattern_add_color_stop_rgba(surface, .55, 1, 1, 1, 0);
        cairo_pattern_add_color_stop_rgba(surface, 1, 0, 0, 0, dark_ ? .08 : .035);
        cairo_set_source(cr, surface);
        cairo_fill_preserve(cr);
        cairo_pattern_destroy(surface);

        auto *rim = cairo_pattern_create_linear(0, 0, 0, 16);
        cairo_pattern_add_color_stop_rgba(rim, 0, 1, 1, 1, dark_ ? .23 : .9);
        cairo_pattern_add_color_stop_rgba(rim, 1, 1, 1, 1, dark_ ? .055 : .15);
        cairo_set_source(cr, rim);
        cairo_set_line_width(cr, 1);
        cairo_stroke(cr);
        cairo_pattern_destroy(rim);
        auto *layout = pango_cairo_create_layout(cr);
        auto *font = pango_font_description_from_string("Noto Sans CJK JP, BIZ UDPGothic, Sans");
        pango_layout_set_single_paragraph_mode(layout, true);
        pango_layout_set_ellipsize(layout, PANGO_ELLIPSIZE_END);
        auto label = [&](const std::string &str, int x, int y, int w, double scale, double opacity) {
            pango_font_description_set_absolute_size(font, rowHeight_ * scale * PANGO_SCALE);
            pango_layout_set_font_description(layout, font);
            pango_layout_set_width(layout, w * PANGO_SCALE);
            pango_layout_set_text(layout, str.c_str(), -1);
            int h;
            pango_layout_get_pixel_size(layout, nullptr, &h);
            color(cr, foreground_, opacity);
            cairo_move_to(cr, x, y + (rowHeight_ - h) / 2.);
            pango_cairo_show_layout(cr, layout);
        };
        for (int i = 0; i < int(rows_.size()); ++i) {
            const int y = padding + i * (rowHeight_ + gap);
            const bool active = i == selected_;
            if (active) {
                cairo_save(cr);
                box(padding, y, w - 2 * padding, rowHeight_, 8);
                cairo_clip(cr);
                color(cr, foreground_, dark_ ? .072 : .045);
                cairo_paint(cr);
                color(cr, accent_, dark_ ? .16 : .19);
                cairo_paint(cr);

                // Let the existing glow fade carry a broad reflection across the row.
                cairo_translate(cr, w * (.76 - 2.6 * alpha_), y);
                cairo_scale(cr, w * .57, rowHeight_ * 1.55);
                auto *light = cairo_pattern_create_radial(0, 0, 0, 0, 0, 1);
                const double intensity = .085 + alpha_ * .55;
                cairo_pattern_add_color_stop_rgba(light, 0, 1, 1, 1, intensity);
                cairo_pattern_add_color_stop_rgba(light, .5, 1, 1, 1, intensity * .4);
                cairo_pattern_add_color_stop_rgba(light, 1, 1, 1, 1, 0);
                cairo_set_source(cr, light);
                cairo_paint(cr);
                cairo_pattern_destroy(light);
                cairo_restore(cr);
            }
            const bool preview = selected_ < 0;
            if (!preview) label(std::to_string(first_ + i + 1), 17, y, 26, .34, active ? .65 : .5);
            const int x = preview ? 16 : 44;
            label(rows_[i], x, y, w - x - 16 - (active && !hint_.empty() ? 160 : 0), .51, 1);
            if (active && !hint_.empty()) label(hint_, w - 164, y, 148, .36, .82);
        }
        cairo_restore(cr);
        pango_font_description_free(font);
        g_object_unref(layout);
    }

    bool render(const std::vector<std::string> &items, int selected, int height, double alpha) {
        rowHeight_ = std::clamp(height, 30, 56);
        first_ = std::max(0, selected) / 8 * 8;
        selected_ = selected - first_;
        alpha_ = alpha;
        rows_.clear();
        int chars = 2;
        for (int i = first_; i < int(items.size()) && i < first_ + 8; ++i) {
            rows_.push_back(items[i]);
            chars = std::max(chars, int(g_utf8_strlen(items[i].c_str(), -1)));
        }
        auto it = selected >= 0 && selected < int(items.size()) ? meanings_.find(items[selected])
                                                                : meanings_.end();
        hint_ = it == meanings_.end() ? "" : it->second;
        if (selected >= 0) chars = std::max(chars, hint_.empty() ? 7 : 3);
        width_ = 2 * shadow + std::min(640, chars * rowHeight_ * 3 / 5 + (selected < 0 ? 32 : 60) +
                                              (hint_.empty() ? 0 : 160));
        height_ = 2 * (shadow + padding) + rows_.size() * (rowHeight_ + gap) - gap;
        return paint();
    }

  public:
    CandidatePanel() {
        std::ifstream file(std::string(g_get_user_config_dir()) + "/glint-ime/meanings.tsv");
        for (std::string line; std::getline(file, line);) {
            auto tab = line.find('\t');
            if (tab != std::string::npos) meanings_[line.substr(0, tab)] = line.substr(tab + 1);
        }
    }
    void theme(const std::string &id) {
        auto get = [&](const char *role) {
            char *hex = glint_theme_color(id.c_str(), role);
            Color c = hex && *hex == '#' ? std::strtoul(hex + 1, nullptr, 16) : 0;
            if (hex) glint_string_free(hex);
            return c;
        };
        background_ = get("background");
        const int r = background_ >> 16, g = (background_ >> 8) & 255, b = background_ & 255;
        dark_ = (299 * r + 587 * g + 114 * b) < 128000;
        foreground_ = dark_ ? 0xffffff : get("foreground");
        accent_ = get("accent");
    }
};

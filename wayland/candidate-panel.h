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
    Color background_, foreground_, border_, accent_;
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
        box(1, 1, width_ - 2, height_ - 2, 9);
        color(cr, background_, .98);
        cairo_fill_preserve(cr);
        color(cr, border_);
        cairo_set_line_width(cr, 1.3);
        cairo_stroke(cr);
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
            int y = 4 + i * rowHeight_;
            bool active = i == selected_;
            if (active) {
                box(4, y, width_ - 8, rowHeight_, 7);
                auto *wash = cairo_pattern_create_linear(4, y, width_ - 4, y + rowHeight_);
                for (int stop : {0, 1}) {
                    cairo_pattern_add_color_stop_rgba(
                        wash, stop, (accent_ >> 16) / 255., ((accent_ >> 8) & 255) / 255.,
                        (accent_ & 255) / 255., (stop ? .17 : .35) + alpha_);
                }
                cairo_set_source(cr, wash);
                cairo_pattern_destroy(wash);
                cairo_fill_preserve(cr);
                color(cr, accent_, .65);
                cairo_stroke(cr);
                // A tapered reflection along the trailing edge.
                cairo_save(cr);
                cairo_translate(cr, width_ - 30, y + rowHeight_ - 2);
                if (hint_.empty()) {
                    cairo_translate(cr, 6, -8);
                    cairo_rotate(cr, -.46);
                }
                cairo_scale(cr, 23, 2);
                auto *light = cairo_pattern_create_radial(0, 0, 0, 0, 0, 1);
                cairo_pattern_add_color_stop_rgba(light, 0, 1, 1, 1, .96);
                cairo_pattern_add_color_stop_rgba(light, 1, 1, 1, 1, 0);
                cairo_pattern_add_color_stop_rgba(light, .45, (accent_ >> 16) / 255.,
                                                  ((accent_ >> 8) & 255) / 255., (accent_ & 255) / 255.,
                                                  .84);
                cairo_set_source(cr, light);
                cairo_paint(cr);
                cairo_pattern_destroy(light);
                cairo_restore(cr);
            } else if (i && i - 1 != selected_) {
                color(cr, foreground_, .13);
                cairo_rectangle(cr, 12, y, width_ - 24, 1);
                cairo_fill(cr);
            }
            bool preview = selected_ < 0;
            if (!preview) label(std::to_string(first_ + i + 1), 14, y, 28, .38, .65);
            int x = preview ? 12 : 42;
            label(rows_[i], x, y, width_ - x - 12 - (active && !hint_.empty() ? 160 : 0), .51,
                  preview ? .65 : 1);
            if (active && !hint_.empty()) label("│ " + hint_, width_ - 168, y, 156, .35, .84);
        }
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
        width_ = std::min(640, chars * rowHeight_ * 3 / 5 + (selected < 0 ? 24 : 54) +
                                   (hint_.empty() ? 0 : 160));
        height_ = rows_.size() * rowHeight_ + 8;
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
        foreground_ = get("foreground");
        border_ = get("border");
        accent_ = get("accent");
    }
};

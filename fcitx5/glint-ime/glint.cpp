// Glint IME v0.1 Fcitx5 addon: thin C++ layer over the Rust C ABI.
//
// Design:
//  * One GlintSession per InputContext (lazily created) so uncommitted preedit
//    survives focus movement between contexts and protected fields are isolated.
//  * The event loop thread never performs inference. Conversion runs in the
//    Rust worker; key events return immediately and a one-shot timer polls
//    glint_session_poll only while pending work / a glow animation exists.
//    When idle no timer is armed (idle drawing stopped).
//  * Glint uses Wayland input panels, with Fcitx handling other and
//    client-side panels. Animation frames never rewrite the client preedit.

#include <algorithm>
#include <chrono>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <functional>
#include <iostream>
#include <memory>
#include <string>
#include <sys/stat.h>
#include <unordered_map>
#include <utility>
#include <vector>

#include <fcitx-config/configuration.h>
#include <fcitx-config/option.h>
#include <fcitx-utils/capabilityflags.h>
#include <fcitx-utils/event.h>
#include <fcitx-utils/handlertable.h>
#include <fcitx-utils/key.h>
#include <fcitx-utils/keysym.h>
#include <fcitx-utils/utf8.h>
#include <fcitx/addonfactory.h>
#include <fcitx/addonmanager.h>
#include <fcitx/candidatelist.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputmethodengine.h>
#include <fcitx/inputmethodentry.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/text.h>
#include <fcitx/userinterface.h>

#include "glint.h"
#include "panel.h"

namespace {

constexpr uint64_t kPollIntervalUsec = 5'000;     // while conversion pending
constexpr uint64_t kGlowFrameUsec = 16'000;       // ~60 Hz glow pulse
constexpr uint64_t kConfigCheckIntervalMs = 500;  // config mtime throttle
constexpr size_t kMaxPageSize = 8;

uint32_t modifierMask(const fcitx::Key &key) {
    uint32_t mods = 0;
    const auto states = key.states();
    if (states.test(fcitx::KeyState::Shift)) mods |= GLINT_MOD_SHIFT;
    if (states.test(fcitx::KeyState::Ctrl)) mods |= GLINT_MOD_CTRL;
    if (states.test(fcitx::KeyState::Alt)) mods |= GLINT_MOD_ALT;
    if (states.test(fcitx::KeyState::Super)) mods |= GLINT_MOD_SUPER;
    return mods;
}

// Map a Fcitx key to the compact name understood by glint-ffi. US layout
// printable ASCII is accepted regardless of Shift (Shift produces the shifted
// symbol via keySymToUTF8); JIS-specific keys are never required.
bool keyName(const fcitx::Key &key, std::string &name) {
    switch (key.sym()) {
    case FcitxKey_space:
        name = "space";
        return true;
    case FcitxKey_Return:
    case FcitxKey_KP_Enter:
        name = "enter";
        return true;
    case FcitxKey_Escape:
        name = "escape";
        return true;
    case FcitxKey_BackSpace:
        name = "backspace";
        return true;
    case FcitxKey_Up:
        name = "up";
        return true;
    case FcitxKey_Down:
        name = "down";
        return true;
    case FcitxKey_Left:
        name = "left";
        return true;
    case FcitxKey_Right:
        name = "right";
        return true;
    case FcitxKey_Tab:
        name = "tab";
        return true;
    case FcitxKey_Home:
        name = "home";
        return true;
    case FcitxKey_End:
        name = "end";
        return true;
    case FcitxKey_Delete:
        name = "delete";
        return true;
    default:
        break;
    }
    const std::string text = fcitx::Key::keySymToUTF8(key.sym());
    if (text.size() == 1 && text[0] >= 0x20 && text[0] <= 0x7e) {
        name = text;
        return true;
    }
    return false;
}

bool isSensitive(const fcitx::InputContext *ic) {
    return ic && ic->capabilityFlags().testAny(
                     fcitx::CapabilityFlag::PasswordOrSensitive);
}

std::string resolveConfigPath() {
    if (const char *env = std::getenv("GLINT_IME_CONFIG"); env && *env) {
        return env;
    }
    if (const char *x = std::getenv("XDG_CONFIG_HOME"); x && *x) {
        return std::string(x) + "/glint-ime/config.toml";
    }
    if (const char *h = std::getenv("HOME"); h && *h) {
        return std::string(h) + "/.config/glint-ime/config.toml";
    }
    return {};
}

std::string trimCopy(const char *raw) {
    return raw ? std::string(raw) : std::string();
}

class GlintCandidateWord final : public fcitx::CandidateWord {
public:
    using SelectFn = std::function<void(fcitx::InputContext *, int)>;

    GlintCandidateWord(int index, const std::string &surface,
                       SelectFn select)
        : fcitx::CandidateWord(fcitx::Text(surface)),
          index_(index), select_(std::move(select)) {}

    void select(fcitx::InputContext *inputContext) const override {
        if (select_ && inputContext) {
            select_(inputContext, index_);
        }
    }

private:
    int index_;
    SelectFn select_;
};

using SessionPtr = std::unique_ptr<GlintSession, void (*)(GlintSession *)>;

struct Snapshot {
    std::string preedit;
    std::vector<std::string> surfaces;
    size_t selected = 0;
    int cursor = -1;
    bool converting = false;
    uint64_t generation = 0;
    bool valid = false;

    bool operator==(const Snapshot &other) const {
        return preedit == other.preedit && surfaces == other.surfaces &&
               selected == other.selected && cursor == other.cursor &&
               converting == other.converting && generation == other.generation;
    }
};

struct ContextState {
    SessionPtr session{nullptr, &glint_session_free};
    bool protectedApplied = false;
    bool panelHidden = false;
    Snapshot snapshot;
    uint64_t previewDueMs = 0;
    bool customPreview = false;
    bool glowActive = false;
    double alpha = 0;
    uint64_t glowStartMs = 0;
    uint64_t glowDurationMs = 0;
};

FCITX_CONFIGURATION(GlintSettings,
    fcitx::ExternalOption tool{this, "Settings", "Glint IME 設定", "glint-settings"};);

class GlintIMEEngine final : public fcitx::InputMethodEngine {
    GlintSettings settings_;

public:
    const fcitx::Configuration *getConfig() const override { return &settings_; }

    explicit GlintIMEEngine(fcitx::Instance *instance)
        : instance_(instance),
          started_(std::chrono::steady_clock::now()),
          configPath_(resolveConfigPath()) {
        const char *diagEnv = std::getenv("GLINT_ADDON_DIAG");
        diag_ = diagEnv && diagEnv[0] != '\0' && std::strcmp(diagEnv, "0") != 0;

        panel_.init(instance_->addonManager().addon("wayland", false));
        packs_.reset(glint_dictionary_preload());
        initConfigSignature();
        refreshTheme();

        destroyedWatch_ = instance_->watchEvent(
            fcitx::EventType::InputContextDestroyed,
            fcitx::EventWatcherPhase::PostInputMethod,
            [this](fcitx::Event &event) {
                auto *ic = static_cast<fcitx::InputContextEvent &>(event)
                               .inputContext();
                if (ic) {
                    panel_.hide(ic);
                    states_.erase(ic);
                    diag("context:destroyed");
                }
            });
        focusInWatch_ = instance_->watchEvent(
            fcitx::EventType::InputContextFocusIn,
            fcitx::EventWatcherPhase::PostInputMethod,
            [this](fcitx::Event &event) {
                auto *ic = static_cast<fcitx::InputContextEvent &>(event)
                               .inputContext();
                if (ic) {
                    onFocusIn(ic);
                }
            });
        focusOutWatch_ = instance_->watchEvent(
            fcitx::EventType::InputContextFocusOut,
            fcitx::EventWatcherPhase::PostInputMethod,
            [this](fcitx::Event &event) {
                auto *ic = static_cast<fcitx::InputContextEvent &>(event)
                               .inputContext();
                if (ic) {
                    onFocusOut(ic);
                }
            });
        capabilityWatch_ = instance_->watchEvent(
            fcitx::EventType::InputContextCapabilityChanged,
            fcitx::EventWatcherPhase::PostInputMethod,
            [this](fcitx::Event &event) {
                auto *ic = static_cast<fcitx::InputContextEvent &>(event)
                               .inputContext();
                if (ic) {
                    onCapabilityChanged(ic);
                }
            });
        capabilityAboutWatch_ = instance_->watchEvent(
            fcitx::EventType::InputContextCapabilityAboutToChange,
            fcitx::EventWatcherPhase::PreInputMethod,
            [this](fcitx::Event &event) {
                auto &capEvent =
                    static_cast<fcitx::CapabilityAboutToChangeEvent &>(event);
                auto *ic = capEvent.inputContext();
                if (ic &&
                    capEvent.newFlags().testAny(
                        fcitx::CapabilityFlag::PasswordOrSensitive)) {
                    onCapabilityAboutToSensitive(ic);
                }
            });
    }

    ~GlintIMEEngine() override {
        capabilityAboutWatch_.reset();
        capabilityWatch_.reset();
        focusOutWatch_.reset();
        focusInWatch_.reset();
        destroyedWatch_.reset();
        if (timer_) {
            timer_->setEnabled(false);
            timer_.reset();
        }
        states_.clear();
        packs_.reset();
        glint_dictionary_shutdown();
    }

    std::vector<fcitx::InputMethodEntry> listInputMethods() override {
        std::vector<fcitx::InputMethodEntry> entries;
        entries.emplace_back("glint-ime", "Glint IME", "ja", "glint-ime");
        entries.back().setNativeName("Glint IME").setLabel("あ");
        return entries;
    }

    void activate(const fcitx::InputMethodEntry &,
                  fcitx::InputContextEvent &event) override {
        auto *ic = event.inputContext();
        if (!ic) {
            return;
        }
        auto it = states_.find(ic);
        if (it == states_.end() || !it->second.session) {
            return;
        }
        auto &state = it->second;
        if (isSensitive(ic)) {
            applyProtected(ic, state, true);
            return;
        }
        applyProtected(ic, state, false);
        state.panelHidden = false;
        refreshPanel(ic, state, true, elapsedMs());
    }

    void deactivate(const fcitx::InputMethodEntry &entry,
                    fcitx::InputContextEvent &event) override {
        auto *ic = event.inputContext();
        if (ic && event.type() == fcitx::EventType::InputContextFocusOut) {
            // Focus movement arrives here as deactivate(FocusOut) as well as
            // reset(FocusOut): preserve uncommitted preedit on the context.
            auto it = states_.find(ic);
            if (it != states_.end()) {
                hidePanel(ic, it->second);
                diag("deactivate:focus-out-preserve");
            }
            return;
        }
        bool capabilityChange = false;
        if (event.type() ==
            fcitx::EventType::InputContextSwitchInputMethod) {
            auto &switchEvent =
                static_cast<fcitx::InputContextSwitchInputMethodEvent &>(event);
            capabilityChange = switchEvent.reason() ==
                               fcitx::InputMethodSwitchedReason::CapabilityChanged;
        }
        diag("deactivate:type=" +
             std::to_string(static_cast<int>(event.type())) +
             ":capability=" + (capabilityChange ? "1" : "0") +
             ":sensitive=" + ((ic && isSensitive(ic)) ? "1" : "0"));
        if (ic && (isSensitive(ic) || capabilityChange)) {
            // Entering/leaving a password/sensitive field (or another
            // capability change): never commit uncommitted preedit into the
            // field. Sensitive contexts discard; other capability changes
            // preserve the session state for reactivation.
            auto it = states_.find(ic);
            if (it != states_.end()) {
                auto &state = it->second;
                if (isSensitive(ic)) {
                    applyProtected(ic, state, true);
                    state.glowActive = false;
                    state.alpha = 0;
                    state.snapshot.valid = false;
                    state.panelHidden = false;
                    clearPanelDisplay(ic);
                    diag("deactivate:protected-discard");
                } else {
                    hidePanel(ic, state);
                    diag("deactivate:capability-preserve");
                }
            }
            return;
        }
        // Switching away from the IME: commit any uncommitted preedit.
        commitAndClear(entry, event);
    }

    void keyEvent(const fcitx::InputMethodEntry &, fcitx::KeyEvent &event) override {
        if (event.isRelease()) {
            return;
        }
        auto *ic = event.inputContext();
        if (!ic) {
            return;
        }
        const uint64_t now = elapsedMs();
        maybeReloadConfig(now);

        const bool sensitive = isSensitive(ic);
        auto found = states_.find(ic);
        if (sensitive) {
            // Password/sensitive fields: always pass through, never compose,
            // convert, learn history, or keep a candidate panel.
            if (found != states_.end()) {
                applyProtected(ic, found->second, true);
            }
            return;
        }
        auto *state = ensureState(ic);
        if (!state) {
            return;
        }
        applyProtected(ic, *state, false);

        const auto key = event.key();
        std::string name;
        if (!keyName(key, name)) {
            return;
        }
        const uint32_t mods = modifierMask(key);
        if (state->session) {
            updateSurroundingContext(ic, state->session.get());
        }
        const int rc = glint_session_key(state->session.get(), name.c_str(),
                                         mods, now);
        if (rc < 0) {
            std::cerr << "glint-ime: key failed rc=" << rc << std::endl;
            return;
        }
        if (rc == GLINT_KEY_PASSTHROUGH) {
            return;
        }
        commitPending(ic, *state);
        refreshPanel(ic, *state, true, now);
        event.filterAndAccept();
        const bool edited = name.size() == 1 || name == "backspace" || name == "delete";
        const bool suggest = edited && !state->snapshot.preedit.empty() &&
                             glint_session_preview_count(state->session.get()) > 0;
        state->previewDueMs = suggest ? now + glint_session_preview_delay_ms(state->session.get()) : 0;
        if (state->previewDueMs || glint_session_has_pending_work(state->session.get())) {
            requestTimer(kPollIntervalUsec);
        }
    }

    void reset(const fcitx::InputMethodEntry &,
               fcitx::InputContextEvent &event) override {
        auto *ic = event.inputContext();
        if (!ic) {
            return;
        }
        auto it = states_.find(ic);
        if (it == states_.end()) {
            return;
        }
        auto &state = it->second;
        diag("reset:" + std::to_string(static_cast<int>(event.type())));
        if (event.type() == fcitx::EventType::InputContextFocusOut) {
            // Preserve uncommitted preedit across focus movement; only hide
            // the panel on the context that lost focus.
            hidePanel(ic, state);
            return;
        }
        commitAndClearSession(ic, state);
    }

private:
    void diag(const std::string &message) const {
        if (!diag_) {
            return;
        }
        std::cerr << "GLINT_ADDON_DIAG=" << message << std::endl;
    }

    uint64_t elapsedMs() const {
        return static_cast<uint64_t>(
            std::chrono::duration_cast<std::chrono::milliseconds>(
                std::chrono::steady_clock::now() - started_)
                .count());
    }

    void initConfigSignature() {
        lastConfigCheckMs_ = elapsedMs();
        configSig_ = statSignature();
        configSigValid_ = configSig_ != 0;
    }

    uint64_t statSignature() const {
        std::string data;
        if (const auto *xdg = std::getenv("XDG_DATA_HOME"); xdg && *xdg) {
            data = xdg;
        } else if (const auto *home = std::getenv("HOME")) {
            data = std::string(home) + "/.local/share";
        }
        const auto root = data + "/glint-ime/dict/";
        return fileSignature(configPath_) ^ (fileSignature(root + "state.json") << 1) ^
               (fileSignature(root + "user.tsv") << 2);
    }

    static uint64_t fileSignature(const std::string &path) {
        if (path.empty()) {
            return 0;
        }
        struct stat st {};
        if (::stat(path.c_str(), &st) != 0) {
            return 0;
        }
        const uint64_t mtime =
            static_cast<uint64_t>(st.st_mtim.tv_sec) * 1000ULL +
            static_cast<uint64_t>(st.st_mtim.tv_nsec) / 1'000'000ULL;
        const uint64_t size = static_cast<uint64_t>(st.st_size);
        return (mtime << 20) ^ (size << 1) ^ 0x9e3779b97f4a7c15ULL;
    }

    void maybeReloadConfig(uint64_t now) {
        if (!configSigValid_) {
            // Retry occasionally when the config did not exist at startup.
            if (now - lastConfigCheckMs_ < kConfigCheckIntervalMs) {
                return;
            }
            const uint64_t sig = statSignature();
            if (sig != 0) {
                configSig_ = sig;
                configSigValid_ = true;
                lastConfigCheckMs_ = now;
                reloadSessions(now);
            } else {
                lastConfigCheckMs_ = now;
            }
            return;
        }
        if (now - lastConfigCheckMs_ < kConfigCheckIntervalMs) {
            return;
        }
        lastConfigCheckMs_ = now;
        const uint64_t sig = statSignature();
        if (sig == configSig_) {
            return;
        }
        configSig_ = sig;
        configSigValid_ = sig != 0;
        reloadSessions(now);
    }

    void reloadSessions(uint64_t now) {
        packs_.reset(glint_dictionary_preload());
        const char *path = configPath_.empty() ? nullptr : configPath_.c_str();
        bool any = false;
        for (auto &entry : states_) {
            auto &state = entry.second;
            if (!state.session) {
                continue;
            }
            if (glint_session_reload_config(state.session.get(), path) ==
                GLINT_OK) {
                any = true;
                state.snapshot.valid = false;
            }
        }
        refreshTheme();
        // On a successful config reload also refresh an active focused panel
        // with the new theme/glow settings without changing input state.
        for (auto &entry : states_) {
            auto *ic = entry.first;
            auto &state = entry.second;
            if (state.session && ic && ic->hasFocus() && !state.panelHidden &&
                !isSensitive(ic)) {
                refreshPanel(ic, state, false, now);
            }
        }
        diag(std::string("config-reload:") + (any ? "ok" : "pending"));
    }

    void refreshTheme() {
        // Read configured theme id via a transient session so session state
        // never mixes with theme resolution.
        const char *path = configPath_.empty() ? nullptr : configPath_.c_str();
        GlintSession *probe = glint_session_new(path);
        std::string themeId = "auto";
        std::string resolved = "breeze-light";
        if (probe) {
            char *tid = glint_session_theme_id(probe);
            if (tid) {
                themeId = tid;
                glint_string_free(tid);
            }
            glint_session_free(probe);
        }
        char *resolvedRaw = glint_theme_resolve(themeId.c_str());
        if (resolvedRaw) {
            resolved = resolvedRaw;
            glint_string_free(resolvedRaw);
        }
        resolvedTheme_ = resolved;
        panel_.theme(resolved);
        glowEnabled_ = glint_theme_glow_enabled(resolved.c_str()) != 0;
        glowDurationMs_ =
            static_cast<uint64_t>(std::max(0, glint_theme_glow_duration_ms(resolved.c_str())));
        glowIntensity_ = glint_theme_glow_intensity(resolved.c_str());
        motionReduced_ = glint_theme_motion_reduced() != 0;
        canAnimate_ = glint_theme_can_animate(motionReduced_ ? 1 : 0,
                                              resolved.c_str()) != 0;

        std::string exportPath;
        if (const char *dir = std::getenv("GLINT_THEME_EXPORT_DIR");
            dir && *dir) {
            char *exported = glint_theme_export_fcitx5(resolved.c_str(), dir);
            if (exported) {
                exportPath = exported;
                glint_string_free(exported);
            }
        } else if (const char *flag = std::getenv("GLINT_THEME_EXPORT_FCITX");
                   flag && flag[0] != '\0' && std::strcmp(flag, "0") != 0) {
            std::string base;
            if (const char *xdg = std::getenv("XDG_DATA_HOME"); xdg && *xdg) {
                base = std::string(xdg) + "/fcitx5/themes/glint-" + resolved;
            } else if (const char *home = std::getenv("HOME"); home && *home) {
                base = std::string(home) + "/.local/share/fcitx5/themes/glint-" +
                       resolved;
            }
            if (!base.empty()) {
                char *exported = glint_theme_export_fcitx5(resolved.c_str(),
                                                           base.c_str());
                if (exported) {
                    exportPath = exported;
                    glint_string_free(exported);
                }
            }
        }
        diag("theme:id=" + themeId + ":resolved=" + resolved +
             ":glow=" + (glowEnabled_ ? "on" : "off") +
             ":duration=" + std::to_string(glowDurationMs_) +
             ":motion_reduced=" + (motionReduced_ ? "1" : "0") +
             ":can_animate=" + (canAnimate_ ? "1" : "0") +
             ":intensity=" + std::to_string(glowIntensity_) +
             (exportPath.empty() ? "" : ":export=" + exportPath));
        (void)glowIntensity_;
    }

    ContextState *ensureState(fcitx::InputContext *ic) {
        auto [it, inserted] = states_.try_emplace(ic);
        auto &state = it->second;
        if (!state.session) {
            const char *path =
                configPath_.empty() ? nullptr : configPath_.c_str();
            GlintSession *raw = glint_session_new(path);
            if (!raw) {
                std::cerr << "glint-ime: glint_session_new failed" << std::endl;
                return nullptr;
            }
            state.session.reset(raw);
            const bool sensitive = isSensitive(ic);
            glint_session_set_protected(raw, sensitive ? 1 : 0);
            state.protectedApplied = sensitive;
            diag("session:created");
        }
        return &state;
    }

    void applyProtected(fcitx::InputContext *ic, ContextState &state,
                        bool sensitive) {
        if (state.protectedApplied == sensitive) {
            return;
        }
        if (state.session) {
            glint_session_set_protected(state.session.get(),
                                        sensitive ? 1 : 0);
        }
        state.protectedApplied = sensitive;
        state.snapshot.valid = false;
        if (sensitive) {
            state.glowActive = false;
            state.alpha = 0;
            state.panelHidden = false;
            clearPanelDisplay(ic);
            diag("protected:on");
        } else {
            diag("protected:off");
        }
    }

    void onFocusIn(fcitx::InputContext *ic) {
        auto it = states_.find(ic);
        if (it == states_.end() || !it->second.session) {
            return;
        }
        auto &state = it->second;
        if (isSensitive(ic)) {
            applyProtected(ic, state, true);
            return;
        }
        applyProtected(ic, state, false);
        state.panelHidden = false;
        refreshPanel(ic, state, true, elapsedMs());
        char *preedit = glint_session_preedit(state.session.get());
        const size_t len = preedit ? std::strlen(preedit) : 0;
        if (preedit) {
            glint_string_free(preedit);
        }
        diag("focus-in:preedit_bytes=" + std::to_string(len));
    }

    void onFocusOut(fcitx::InputContext *ic) {
        auto it = states_.find(ic);
        if (it == states_.end()) {
            return;
        }
        hidePanel(ic, it->second);
        diag("focus-out:preserve");
    }

    void onCapabilityChanged(fcitx::InputContext *ic) {
        auto it = states_.find(ic);
        if (it == states_.end() || !it->second.session) {
            return;
        }
        auto &state = it->second;
        if (isSensitive(ic)) {
            applyProtected(ic, state, true);
            return;
        }
        applyProtected(ic, state, false);
        state.panelHidden = false;
        refreshPanel(ic, state, true, elapsedMs());
    }

    void onCapabilityAboutToSensitive(fcitx::InputContext *ic) {
        auto it = states_.find(ic);
        if (it == states_.end() || !it->second.session) {
            return;
        }
        auto &state = it->second;
        // The capability flag is not updated yet at this phase; discard the
        // uncommitted preedit now so deactivation can never commit it through
        // commitString() into a soon-to-be-password field.
        applyProtected(ic, state, true);
        state.glowActive = false;
        state.alpha = 0;
        state.snapshot.valid = false;
        state.panelHidden = false;
        clearPanelDisplay(ic);
        diag("capability-about:discard-preedit");
    }

    void hidePanel(fcitx::InputContext *ic, ContextState &state) {
        state.glowActive = false;
        state.alpha = 0;
        state.previewDueMs = 0;
        state.panelHidden = true;
        state.snapshot.valid = false;
        clearPanelDisplay(ic);
    }

    void clearPanelDisplay(fcitx::InputContext *ic) {
        if (!ic) {
            return;
        }
        panel_.hide(ic);
        ic->inputPanel().setCandidateList(nullptr);
        ic->inputPanel().setAuxUp(fcitx::Text());
        ic->inputPanel().setPreedit(fcitx::Text());
        ic->inputPanel().setClientPreedit(fcitx::Text());
        ic->updatePreedit();
        ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
    }

    void clearSessionComposition(GlintSession *session, uint64_t now) {
        if (!session) {
            return;
        }
        for (int i = 0; i < 5; ++i) {
            char *preedit = glint_session_preedit(session);
            const bool hasPreedit = preedit && preedit[0] != '\0';
            if (preedit) {
                glint_string_free(preedit);
            }
            const bool active =
                hasPreedit || glint_session_candidate_count(session) > 0 ||
                glint_session_classify(session) == GLINT_CLASS_CONVERTING;
            if (!active) {
                break;
            }
            if (glint_session_cancel(session, now) <= 0) {
                break;
            }
        }
    }

    void commitAndClearSession(fcitx::InputContext *ic, ContextState &state) {
        const uint64_t now = elapsedMs();
        if (state.session) {
            if (!isSensitive(ic) && ic->hasFocus()) {
                if (glint_session_commit_implicit(state.session.get()) ==
                    GLINT_OK) {
                    commitPending(ic, state);
                }
            }
            clearSessionComposition(state.session.get(), now);
        }
        state.glowActive = false;
        state.alpha = 0;
        state.panelHidden = false;
        state.snapshot.valid = false;
        clearPanelDisplay(ic);
    }

    void commitAndClear(const fcitx::InputMethodEntry &,
                        fcitx::InputContextEvent &event) {
        auto *ic = event.inputContext();
        if (!ic) {
            return;
        }
        auto it = states_.find(ic);
        if (it == states_.end()) {
            return;
        }
        commitAndClearSession(ic, it->second);
    }

    void commitPending(fcitx::InputContext *ic, ContextState &) {
        if (!ic) {
            return;
        }
        auto it = states_.find(ic);
        if (it == states_.end() || !it->second.session) {
            return;
        }
        char *commit = glint_session_take_commit(it->second.session.get());
        if (!commit) {
            return;
        }
        ic->commitString(commit);
        glint_string_free(commit);
    }

    void updateSurroundingContext(fcitx::InputContext *ic, GlintSession *session) {
        if (!ic || !session) {
            return;
        }
        const auto &surrounding = ic->surroundingText();
        std::string left;
        if (surrounding.isValid() && !surrounding.text().empty() &&
            surrounding.cursor() > 0) {
            const auto &text = surrounding.text();
            const size_t chars = std::min<size_t>(
                surrounding.cursor(), fcitx::utf8::length(text));
            const size_t byteCount = static_cast<size_t>(
                fcitx::utf8::ncharByteLength(text.begin(), chars));
            left = text.substr(0, byteCount);
            const size_t leftChars = fcitx::utf8::length(left);
            if (leftChars > 40) {
                const auto begin = fcitx::utf8::nextNChar(
                    left.begin(), leftChars - 40);
                left.erase(0, static_cast<size_t>(
                                  std::distance(left.begin(), begin)));
            }
        }
        glint_session_set_context(session, left.c_str());
    }

    void selectAndCommit(fcitx::InputContext *ic, int index, uint64_t generation) {
        if (!ic) {
            return;
        }
        auto it = states_.find(ic);
        if (it == states_.end() || !it->second.session) {
            return;
        }
        auto &state = it->second;
        if (isSensitive(ic)) {
            applyProtected(ic, state, true);
            return;
        }
        if (glint_session_generation(state.session.get()) != generation) {
            return;
        }
        if (glint_session_select(state.session.get(),
                                 static_cast<size_t>(index)) != GLINT_OK) {
            return;
        }
        if (glint_session_commit_selected(state.session.get()) != GLINT_OK) {
            return;
        }
        commitPending(ic, state);
        refreshPanel(ic, state, true, elapsedMs());
    }

    void maybeStartGlow(ContextState &state, uint64_t now) {
        if (!state.session) {
            return;
        }
        if (!canAnimate_) return;
        const int duration = static_cast<int>(glowDurationMs_);
        state.glowActive = true;
        state.alpha = glowIntensity_;
        state.glowStartMs = now;
        state.glowDurationMs = static_cast<uint64_t>(duration);
        diag("glow:start:" + std::to_string(duration));
        requestTimer(kGlowFrameUsec);
    }

    void updateGlow(ContextState &state, uint64_t now) {
        if (!state.glowActive) {
            state.alpha = 0;
            return;
        }
        if (now >= state.glowStartMs + state.glowDurationMs) {
            state.glowActive = false;
            state.alpha = 0;
            diag("glow:stop");
            return;
        }
        const uint64_t elapsed = now - state.glowStartMs;
        state.alpha = glint_glow_alpha(elapsed, state.glowDurationMs, glowIntensity_);
    }

    void refreshPanel(fcitx::InputContext *ic, ContextState &state, bool force,
                      uint64_t now) {
        if (!ic || !state.session) {
            return;
        }
        if (isSensitive(ic)) {
            applyProtected(ic, state, true);
            return;
        }
        if (state.panelHidden) {
            state.panelHidden = false;
            force = true;
        }
        auto *session = state.session.get();
        char *preeditRaw = glint_session_preedit(session);
        std::string preedit = trimCopy(preeditRaw);
        if (preeditRaw) {
            glint_string_free(preeditRaw);
        }
        const bool preview = glint_session_classify(session) == GLINT_CLASS_COMPOSING;
        const size_t total = glint_session_candidate_count(session);
        const size_t count = preview ? std::min<size_t>(total, glint_session_preview_count(session)) : total;
        const size_t selected = glint_session_selected_index(session);
        const int cursor =
            preedit.empty() ? -1 : glint_session_preedit_cursor(session);
        std::vector<std::string> surfaces;
        surfaces.reserve(count);
        for (size_t i = 0; i < count; ++i) {
            char *surface = glint_session_candidate_surface(session, i);
            surfaces.emplace_back(surface ? surface : "");
            if (surface) glint_string_free(surface);
            if (diag_) {
                char *source = glint_session_candidate_source(session, i);
                if (source && std::strcmp(source, "mitsume") == 0) {
                    diag("candidate-source:mitsume");
                }
                if (source) glint_string_free(source);
            }
        }
        const uint64_t generation = glint_session_generation(session);

        if (!preview && count > 0 && (surfaces != state.snapshot.surfaces || selected != state.snapshot.selected || !state.snapshot.converting)) {
            maybeStartGlow(state, now);
        }
        updateGlow(state, now);


        Snapshot snapshot{preedit, surfaces, selected, cursor, !preview,
                          generation, true};
        if (!force && state.snapshot.valid && snapshot == state.snapshot) {
            return;
        }
        state.snapshot = snapshot;

        fcitx::Text preeditText;
        if (!preedit.empty()) {
            preeditText = fcitx::Text(preedit);
            if (cursor >= 0 && cursor <= static_cast<int>(preedit.size())) {
                preeditText.setCursor(cursor);
            }
        }
        const bool inlinePreedit =
            ic->capabilityFlags().test(fcitx::CapabilityFlag::Preedit);
        ic->inputPanel().setClientPreedit(inlinePreedit ? preeditText : fcitx::Text());
        ic->inputPanel().setPreedit(inlinePreedit ? fcitx::Text() : preeditText);
        if (count == 0) {
            ic->inputPanel().setAuxUp(fcitx::Text());
            // Keep the last unselected list through partial romaji, debounce and
            // inference. Its callbacks retain the old generation, so clicks
            // cannot commit it. Escape restores ASCII and ends the preview.
            const auto previous = ic->inputPanel().candidateList();
            const bool keepPreview = glint_session_preview_count(session) > 0 && ((previous && previous->cursorIndex() < 0) || state.customPreview) &&
                !preedit.empty() && static_cast<unsigned char>(preedit.front()) >= 0x80 &&
                cursor == static_cast<int>(preedit.size());
            if (!keepPreview) {
                panel_.hide(ic);
                state.customPreview = false;
                ic->inputPanel().setCandidateList(nullptr);
            }
        } else {
            auto list = std::make_unique<fcitx::CommonCandidateList>();
            list->setLayoutHint(fcitx::CandidateLayoutHint::Vertical);
            list->setPageSize(
                static_cast<int>(std::min<size_t>(count, kMaxPageSize)));
            for (size_t i = 0; i < count; ++i) {
                list->append<GlintCandidateWord>(
                    static_cast<int>(i), surfaces[i],
                    [this, ic, generation](fcitx::InputContext *context,
                                           int index) {
                        if (context != ic) {
                            return;
                        }
                        selectAndCommit(context, index, generation);
                    });
            }
            std::string hint = "[Tabキーで選択]";
            if (!preview) {
                const auto index = std::min(selected, count - 1);
                list->setGlobalCursorIndex(static_cast<int>(index));
                hint = "[" + std::to_string(index + 1) + "/" + std::to_string(total) + "]";
            }
            const bool custom = inlinePreedit && panel_.show(ic, surfaces,
                hint, preview ? -1 : static_cast<int>(selected), preview ? 0 : state.alpha,
                [this, ic, generation](int i) { selectAndCommit(ic, i, generation); });
            state.customPreview = custom && preview;
            if (custom) {
                ic->inputPanel().setAuxUp(fcitx::Text());
                ic->inputPanel().setCandidateList(nullptr);
            } else {
                panel_.hide(ic);
                ic->inputPanel().setAuxUp(fcitx::Text(hint));
                ic->inputPanel().setCandidateList(std::move(list));
            }
        }
        ic->updatePreedit();
        ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
    }

    void requestTimer(uint64_t delayUsec) {
        nextTimerDelayUsec_ = delayUsec;
        if (inTimerCallback_) {
            // The callback will re-arm using nextTimerDelayUsec_ when it
            // returns true; do not arm a second time mid-callback.
            return;
        }
        const uint64_t now = fcitx::now(CLOCK_MONOTONIC);
        if (!timer_) {
            timer_ = instance_->eventLoop().addTimeEvent(
                CLOCK_MONOTONIC, now + delayUsec, 1'000,
                [this](fcitx::EventSourceTime *source, uint64_t) {
                    timerArmed_ = false;
                    inTimerCallback_ = true;
                    const bool need = onTimer();
                    inTimerCallback_ = false;
                    if (need) {
                        source->setTime(fcitx::now(CLOCK_MONOTONIC) +
                                        nextTimerDelayUsec_);
                        source->setEnabled(true);
                        timerArmed_ = true;
                    } else {
                        diag("timer:idle-stop");
                    }
                    return need;
                });
            timerArmed_ = true;
            diag("timer:start");
            return;
        }
        timer_->setTime(now + delayUsec);
        if (!timerArmed_) {
            timer_->setEnabled(true);
            timerArmed_ = true;
            diag("timer:start");
        }
    }

    bool onTimer() {
        const uint64_t now = elapsedMs();
        maybeReloadConfig(now);
        bool needMore = false;
        uint64_t nextDelay = kPollIntervalUsec;
        for (auto &entry : states_) {
            auto *ic = entry.first;
            auto &state = entry.second;
            if (!state.session || !ic) {
                continue;
            }
            if (isSensitive(ic)) {
                if (!state.protectedApplied) {
                    applyProtected(ic, state, true);
                }
                continue;
            }
            if (state.previewDueMs && now >= state.previewDueMs) {
                state.previewDueMs = 0;
                if (ic->hasFocus() && !state.panelHidden) {
                    glint_session_preview(state.session.get(), now);
                }
            }
            const int events = glint_session_poll(state.session.get(), now);
            const bool pending =
                state.previewDueMs || glint_session_has_pending_work(state.session.get()) != 0;
            if (events != 0 && ic->hasFocus()) {
                commitPending(ic, state);
                refreshPanel(ic, state, false, now);
            }
            if (pending) {
                needMore = true;
                nextDelay = std::min(nextDelay, kPollIntervalUsec);
            }
            if (state.glowActive) {
                if (!ic->hasFocus() || state.panelHidden) {
                    state.glowActive = false;
                    state.alpha = 0;
                } else {
                    updateGlow(state, now);
                    panel_.frame(ic, state.alpha);
                    if (state.glowActive) {
                        needMore = true;
                        nextDelay = std::min(nextDelay, kGlowFrameUsec);
                    }
                }
            }
        }
        // A refresh above may have started a new glow animation.
        if (!needMore) {
            for (const auto &entry : states_) {
                if (entry.second.glowActive) {
                    needMore = true;
                    nextDelay = std::min(nextDelay, kGlowFrameUsec);
                    break;
                }
            }
        }
        nextTimerDelayUsec_ = nextDelay;
        return needMore;
    }

    fcitx::Instance *instance_;
    std::chrono::steady_clock::time_point started_;
    std::string configPath_;
    bool diag_ = false;

    uint64_t configSig_ = 0;
    bool configSigValid_ = false;
    uint64_t lastConfigCheckMs_ = 0;

    std::unique_ptr<GlintDictionary, decltype(&glint_dictionary_free)> packs_{nullptr, &glint_dictionary_free};
    GlintPanel panel_;
    std::string resolvedTheme_;
    bool glowEnabled_ = false;
    uint64_t glowDurationMs_ = 0;
    double glowIntensity_ = 0.0;
    bool motionReduced_ = false;
    bool canAnimate_ = false;

    std::unordered_map<fcitx::InputContext *, ContextState> states_;
    std::unique_ptr<fcitx::EventSourceTime> timer_;
    bool timerArmed_ = false;
    bool inTimerCallback_ = false;
    uint64_t nextTimerDelayUsec_ = kPollIntervalUsec;

    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>>
        destroyedWatch_;
    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>> focusInWatch_;
    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>> focusOutWatch_;
    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>>
        capabilityWatch_;
    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>>
        capabilityAboutWatch_;
};

class Factory final : public fcitx::AddonFactory {
public:
    fcitx::AddonInstance *create(fcitx::AddonManager *manager) override {
        return new GlintIMEEngine(manager->instance());
    }
};

} // namespace

FCITX_ADDON_FACTORY(Factory)

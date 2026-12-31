// Isolated Fcitx5 TestFrontend driver for the Glint IME addon (W6).
// Only compiled with -DGLINT_BUILD_TEST_DRIVER=ON and loaded in an isolated
// HOME/XDG/DBus profile by scripts/check-fcitx5. No real user data is touched.

#include <algorithm>
#include <chrono>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <functional>
#include <iostream>
#include <memory>
#include <sstream>
#include <string>
#include <vector>

#include <fcitx-utils/capabilityflags.h>
#include <fcitx-utils/event.h>
#include <fcitx-utils/key.h>
#include <fcitx-utils/keysym.h>
#include <fcitx/addonfactory.h>
#include <fcitx/addonmanager.h>
#include <fcitx/candidatelist.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputcontextmanager.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <testfrontend_public.h>

namespace {

class GlintTestDriver final : public fcitx::AddonInstance {
public:
    explicit GlintTestDriver(fcitx::AddonManager *manager)
        : instance_(manager->instance()) {
        instance_->eventDispatcher().schedule([this] { begin(); });
    }

private:
    fcitx::InputContext *contextOf(fcitx::ICUUID uuid) {
        return instance_->inputContextManager().findByUUID(uuid);
    }

    bool sendNamed(fcitx::ICUUID uuid, const std::string &name) {
        if (!frontend_) {
            return false;
        }
        auto *context = contextOf(uuid);
        if (!context) {
            return false;
        }
        return frontend_->call<fcitx::ITestFrontend::sendKeyEvent>(
            uuid, fcitx::Key(name), false);
    }

    bool sendSym(fcitx::ICUUID uuid, fcitx::KeySym sym,
                 fcitx::KeyStates states = fcitx::KeyStates()) {
        if (!frontend_) {
            return false;
        }
        auto *context = contextOf(uuid);
        if (!context) {
            return false;
        }
        return frontend_->call<fcitx::ITestFrontend::sendKeyEvent>(
            uuid, fcitx::Key(sym, states), false);
    }

    bool sendChar(fcitx::ICUUID uuid, char c) {
        return sendSym(uuid, static_cast<fcitx::KeySym>(
                                static_cast<unsigned char>(c)),
                       fcitx::KeyStates());
    }

    bool sendSpaceWith(fcitx::ICUUID uuid, bool shift, bool ctrl, bool alt) {
        fcitx::KeyStates states;
        if (shift) {
            states |= fcitx::KeyState::Shift;
        }
        if (ctrl) {
            states |= fcitx::KeyState::Ctrl;
        }
        if (alt) {
            states |= fcitx::KeyState::Alt;
        }
        return sendSym(uuid, FcitxKey_space, states);
    }

    bool type(fcitx::ICUUID uuid, const std::string &text) {
        bool accepted = true;
        for (const char c : text) {
            accepted = sendChar(uuid, c) && accepted;
        }
        return accepted;
    }

    fcitx::InputContext *context() {
        return contextOf(context_);
    }

    std::string preedit(fcitx::ICUUID uuid) {
        auto *context = contextOf(uuid);
        if (!context) {
            return {};
        }
        return context->inputPanel().preedit().toString();
    }

    std::string preedit() {
        return preedit(context_);
    }

    int preeditCursor(fcitx::ICUUID uuid) {
        auto *context = contextOf(uuid);
        if (!context) {
            return -1;
        }
        return context->inputPanel().preedit().cursor();
    }

    std::shared_ptr<fcitx::CandidateList> candidateList(fcitx::ICUUID uuid) {
        auto *context = contextOf(uuid);
        if (!context) {
            return {};
        }
        return context->inputPanel().candidateList();
    }

    std::shared_ptr<fcitx::CandidateList> candidateList() {
        return candidateList(context_);
    }

    void waitFor(std::function<void()> callback, uint64_t delay = 300'000) {
        timers_.push_back(instance_->eventLoop().addTimeEvent(
            CLOCK_MONOTONIC, fcitx::now(CLOCK_MONOTONIC) + delay, 1'000,
            [callback = std::move(callback)](fcitx::EventSourceTime *,
                                            uint64_t) {
                callback();
                return false;
            }));
    }

    void fail(const std::string &reason) {
        if (failed_) {
            return;
        }
        failed_ = true;
        std::cerr << "GLINT_TEST_DRIVER=FAIL " << reason << '\n' << std::flush;
        destroyContexts();
        instance_->exit();
    }

    void destroyContexts() {
        if (!frontend_) {
            return;
        }
        if (hasContext2_) {
            frontend_->call<fcitx::ITestFrontend::destroyInputContext>(
                context2_);
            hasContext2_ = false;
        }
        if (hasContext_) {
            frontend_->call<fcitx::ITestFrontend::destroyInputContext>(
                context_);
            hasContext_ = false;
        }
    }

    void finish() {
        if (failed_) {
            return;
        }
        destroyContexts();
        std::cout << "GLINT_TEST_DRIVER=" << (accepted_ ? "PASS" : "FAIL") << '\n'
                  << std::flush;
        instance_->exit();
    }

    void begin() {
        auto *frontend = instance_->addonManager().addon("testfrontend");
        if (!frontend) {
            fail("missing testfrontend");
            return;
        }
        frontend_ = frontend;
        hasContext_ = true;
        context_ = frontend_->call<fcitx::ITestFrontend::createInputContext>(
            "glint-ime-isolated-test");
        waitFor([this] { stageTypeAndConvert(); }, 50'000);
    }

    // 1. Basic conversion -> candidates -> selection -> commit.
    void stageTypeAndConvert() {
        accepted_ = type(context_, "kyou") && accepted_;
        if (preedit() != "きょう") {
            fail("preedit after typing kyou was '" + preedit() + "'");
            return;
        }
        auto *ic = context();
        const auto flags = ic->capabilityFlags();
        ic->setCapabilityFlags(flags | fcitx::CapabilityFlag::Preedit);
        const auto &panel = ic->inputPanel();
        if (!panel.preedit().empty() || panel.clientPreedit().toString() != "きょう" ||
            panel.clientPreedit().cursor() != 9) {
            fail("inline preedit or cursor missing, or duplicated in panel");
            return;
        }
        ic->setCapabilityFlags(flags);
        if (preedit() != "きょう" || !panel.clientPreedit().empty()) {
            fail("preedit did not return to panel");
            return;
        }
        waitCandidates(0, [this] {
            auto list = candidateList();
            if (context()->inputPanel().auxUp().toString() != "[Tabキーで選択]" ||
                list->size() > 3 || list->cursorIndex() != -1 || preedit() != "きょう") {
                fail("live candidates changed the reading or selected a candidate");
                return;
            }
            accepted_ = sendChar(context_, 'h') && accepted_;
            waitFor([this, list] {
                if (candidateList() != list || preedit() != "きょうh") {
                    fail("preview disappeared during incomplete romaji");
                    return;
                }
                accepted_ = sendChar(context_, 'a') && accepted_;
                list->candidate(0).select(context());
                if (candidateList() != list || preedit() != "きょうは") {
                    fail("preview disappeared or stale click committed during debounce");
                    return;
                }
                waitCandidates(0, [this] {
                    frontend_->call<fcitx::ITestFrontend::pushCommitExpectation>("きょうは");
                    accepted_ = sendNamed(context_, "Return") && accepted_;
                    if (candidateList() || !context()->inputPanel().auxUp().empty()) {
                        fail("preview remained after commit");
                        return;
                    }
                    accepted_ = type(context_, "kyou") && accepted_;
                    waitCandidates(0, [this] { stageSelectPreview(); });
                }, list);
            }, 90'000);
        });
    }

    void stageSelectPreview() {
        const auto started = std::chrono::steady_clock::now();
        const bool tabAccepted = sendNamed(context_, "Tab");
        const auto keyMs = std::chrono::duration_cast<std::chrono::milliseconds>(
                               std::chrono::steady_clock::now() - started)
                               .count();
        if (!tabAccepted || !candidateList() || candidateList()->cursorIndex() != 0) {
            fail("Tab key was not accepted during composition");
            return;
        }
        if (keyMs > 100) {
            fail("Tab key blocked event loop for " + std::to_string(keyMs) +
                 "ms");
            return;
        }
        std::cout << "GLINT_TEST_KEY_RETURN_MS=" << keyMs << '\n' << std::flush;
        waitCandidates(0, [this] { stageOnCandidates(); });
    }

    template <typename Next>
    void waitCandidates(int attempt, Next next,
                        std::shared_ptr<fcitx::CandidateList> previous = nullptr) {
        auto list = candidateList();
        if (previous && !list) {
            fail("preview disappeared while waiting for updated candidates");
            return;
        }
        if (list && list != previous && list->size() > 0) {
            next();
            return;
        }
        if (attempt >= 160) {
            fail("conversion candidates did not appear");
            return;
        }
        waitFor([this, attempt, next, previous] { waitCandidates(attempt + 1, next, previous); },
                25'000);
    }

    void stageOnCandidates() {
        auto list = candidateList();
        if (!list || list->size() == 0) {
            fail("candidate list vanished");
            return;
        }
        const auto suffix = "/" + std::to_string(list->toBulk()->totalSize()) + "]";
        if (context()->inputPanel().auxUp().toString() != "[1" + suffix) {
            fail("incorrect candidate count after Tab");
            return;
        }
        if (list->layoutHint() != fcitx::CandidateLayoutHint::Vertical) {
            fail("candidate list should be vertical");
            return;
        }
        const std::string p = preedit();
        if (p != "きょう") {
            fail("preedit was not preserved during conversion: '" + p + "'");
            return;
        }
        std::cout << "GLINT_TEST_CANDIDATE_COUNT=" << list->size() << '\n';
        for (int i = 0; i < list->size() && i < 8; ++i) {
            std::cout << "GLINT_TEST_CANDIDATE_" << i << "="
                      << list->candidate(i).text().toString() << "|"
                      << list->candidate(i).comment().toString() << '\n';
        }
        std::cout << std::flush;
        if (list->candidate(0).text().toString().empty()) {
            fail("empty first candidate");
            return;
        }
        int chosen = 0;
        if (list->size() > 1) {
            accepted_ = sendNamed(context_, "Down") && accepted_;
            auto moved = candidateList();
            if (!moved || moved->cursorIndex() != 1 ||
                context()->inputPanel().auxUp().toString() != "[2" + suffix) {
                fail("down key did not change selected candidate");
                return;
            }
            chosen = 1;
            accepted_ = sendNamed(context_, "Up") && accepted_;
            auto back = candidateList();
            if (!back || back->cursorIndex() != 0) {
                fail("up key did not change selected candidate");
                return;
            }
            accepted_ = sendNamed(context_, "Down") && accepted_;
            chosen = 1;
        }
        auto current = candidateList();
        if (!current || chosen >= current->size()) {
            fail("selection state invalid");
            return;
        }
        const std::string expected = current->candidate(chosen).text().toString();
        expectCommit_ = expected;
        frontend_->call<fcitx::ITestFrontend::pushCommitExpectation>(expected);
        accepted_ = sendNamed(context_, "Return") && accepted_;
        waitFor([this] { stageOnCommitted(); }, 40'000);
    }

    void stageOnCommitted() {
        if (preedit() != "" || candidateList() || !context()->inputPanel().auxUp().empty()) {
            fail("panel not cleared after commit (preedit='" + preedit() + "')");
            return;
        }
        std::cout << "GLINT_TEST_COMMIT=" << expectCommit_ << '\n' << std::flush;
        stageCancelStart();
    }

    // 2. Cancel restores the original raw keys.
    void stageCancelStart() {
        accepted_ = type(context_, "henkan") && accepted_;
        if (preedit() != "へんかん") {
            fail("preedit after typing henkan was '" + preedit() + "'");
            return;
        }
        accepted_ = sendNamed(context_, "space") && accepted_;
        waitCandidates(0, [this] { stageOnCancelReady(); });
    }

    void stageOnCancelReady() {
        auto list = candidateList();
        if (!list || list->size() == 0) {
            fail("no candidates before cancel");
            return;
        }
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        if (preedit() != "henkan") {
            fail("cancel did not restore original raw preedit: '" + preedit() +
                 "'");
            return;
        }
        if (candidateList()) {
            fail("candidate list remained after cancel");
            return;
        }
        std::cout << "GLINT_TEST_CANCEL_RESTORED=henkan\n" << std::flush;
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        if (preedit() != "") {
            fail("second escape did not clear preedit: '" + preedit() + "'");
            return;
        }
        stageMidEdit();
    }

    // 3. Mid-input editing, cursor movement, insertion, delete.
    void stageMidEdit() {
        accepted_ = type(context_, "suironnennjinn") && accepted_;
        if (preedit() != "すいろんえんじん") {
            fail("incorrect nn boundary: " + preedit());
            return;
        }
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        accepted_ = type(context_, "konnkaiha") && accepted_;
        for (const auto *expected : {"こんかい", "こんか", "こん", "こ", ""}) {
            accepted_ = sendSym(context_, FcitxKey_BackSpace) && accepted_;
            if (preedit() != expected) {
                fail("kana backspace produced '" + preedit() + "'");
                return;
            }
        }
        accepted_ = type(context_, "kyou") && accepted_;
        if (preedit() != "きょう") {
            fail("mid-edit: preedit after kyou '" + preedit() + "'");
            return;
        }
        if (preeditCursor(context_) != 9) {
            fail("mid-edit: cursor not at end byte 9: " +
                 std::to_string(preeditCursor(context_)));
            return;
        }
        accepted_ = sendSym(context_, FcitxKey_Left) && accepted_;
        if (preeditCursor(context_) != 6 || preedit() != "きょう") {
            fail("mid-edit: Left cursor/preedit wrong: cursor=" +
                 std::to_string(preeditCursor(context_)) + " preedit='" +
                 preedit() + "'");
            return;
        }
        accepted_ = sendChar(context_, 'i') && accepted_;
        if (preedit() != "きょいう") {
            fail("mid-edit: insertion produced '" + preedit() + "'");
            return;
        }
        accepted_ = sendSym(context_, FcitxKey_BackSpace) && accepted_;
        if (preedit() != "きょう" || preeditCursor(context_) != 6) {
            fail("mid-edit: mid-backspace wrong: '" + preedit() + "' cursor=" +
                 std::to_string(preeditCursor(context_)));
            return;
        }
        accepted_ = sendSym(context_, FcitxKey_Home) && accepted_;
        if (preeditCursor(context_) != 0 || preedit() != "きょう") {
            fail("mid-edit: Home cursor wrong");
            return;
        }
        accepted_ = sendSym(context_, FcitxKey_Delete) && accepted_;
        if (preedit() != "よう") {
            fail("mid-edit: Delete produced '" + preedit() + "'");
            return;
        }
        accepted_ = sendSym(context_, FcitxKey_End) && accepted_;
        if (preeditCursor(context_) != 6) {
            fail("mid-edit: End cursor=" +
                 std::to_string(preeditCursor(context_)));
            return;
        }
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        if (preedit() != "you") {
            fail("mid-edit: cancel restore '" + preedit() + "'");
            return;
        }
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        if (preedit() != "") {
            fail("mid-edit: clear failed '" + preedit() + "'");
            return;
        }
        std::cout << "GLINT_TEST_MID_EDIT=PASS\n" << std::flush;
        accepted_ = type(context_, "minasankonnnichiha-") && accepted_;
        accepted_ = sendSym(context_, FcitxKey_exclam, fcitx::KeyState::Shift) && accepted_;
        if (preedit() != "みなさんこんにちはー！") {
            fail("punctuation broke composition: " + preedit());
            return;
        }
        accepted_ = sendNamed(context_, "space") && accepted_;
        waitCandidates(0, [this] {
            const auto first = candidateList()->candidate(0).text().toString();
            if (first.find("こんにちはー！") == std::string::npos) {
                fail("punctuation missing from conversion: " + first);
                return;
            }
            frontend_->call<fcitx::ITestFrontend::pushCommitExpectation>(first);
            accepted_ = sendNamed(context_, "Return") && accepted_;
            std::cout << "GLINT_TEST_PUNCTUATION=" << first << '\n' << std::flush;
            stageLiteral();
        });
    }

    // 4. URL/code literal and long input preservation (standard UI fallback).
    void stageLiteral() {
        const std::string url = "https://example.invalid/abc?q=1&x=2";
        long maxKeyMs = 0;
        for (const char c : url) {
            const auto started = std::chrono::steady_clock::now();
            const bool ok = sendChar(context_, c);
            const auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(
                                std::chrono::steady_clock::now() - started)
                                .count();
            maxKeyMs = std::max<long>(maxKeyMs, static_cast<long>(ms));
            accepted_ = ok && accepted_;
        }
        if (maxKeyMs > 100) {
            fail("literal typing blocked event loop " +
                 std::to_string(maxKeyMs) + "ms");
            return;
        }
        if (preedit() != url) {
            fail("literal URL preedit was '" + preedit() + "'");
            return;
        }
        accepted_ = sendNamed(context_, "space") && accepted_;
        auto list = candidateList();
        bool found = false;
        if (list) {
            for (int i = 0; i < list->size(); ++i) {
                if (list->candidate(i).text().toString() == url) {
                    if (!list->candidate(i).comment().empty()) {
                        fail("literal candidate exposed its internal source");
                        return;
                    }
                    found = true;
                }
            }
        }
        if (!found) {
            fail("literal URL not preserved in fallback candidates");
            return;
        }
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        if (preedit() != url || candidateList()) {
            fail("literal URL cancel restore failed: '" + preedit() + "'");
            return;
        }
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        if (preedit() != "") {
            fail("literal URL clear failed");
            return;
        }

        std::string expected;
        for (int i = 0; i < 60; ++i) {
            accepted_ = sendChar(context_, 'a') && accepted_;
            expected += "あ";
        }
        if (preedit() != expected) {
            fail("long input preedit mismatch len=" +
                 std::to_string(preedit().size()));
            return;
        }
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        if (preedit() != "") {
            fail("long input clear failed");
            return;
        }
        std::cout << "GLINT_TEST_LITERAL=PASS\n" << std::flush;
        std::cout << "GLINT_TEST_LONG_INPUT=PASS\n" << std::flush;
        stageSwitch();
    }

    std::string configPath() {
        const char *path = std::getenv("GLINT_IME_CONFIG");
        return path ? std::string(path) : std::string();
    }

    std::string readFile(const std::string &path) {
        std::ifstream in(path);
        std::ostringstream out;
        out << in.rdbuf();
        return out.str();
    }

    void writeSwitchKeys(const std::string &path,
                         const std::string &switchKeysLine) {
        const std::string text = readFile(path);
        std::istringstream in(text);
        std::ostringstream out;
        std::string line;
        bool replaced = false;
        while (std::getline(in, line)) {
            std::string trimmed = line;
            const auto first = trimmed.find_first_not_of(" \t");
            if (first != std::string::npos) {
                trimmed = trimmed.substr(first);
            }
            if (trimmed.rfind("switch_keys", 0) == 0) {
                out << switchKeysLine << '\n';
                replaced = true;
            } else {
                out << line << '\n';
            }
        }
        if (!replaced) {
            out << switchKeysLine << '\n';
        }
        std::ofstream file(path, std::ios::trunc);
        file << out.str();
        file.close();
    }

    // 5. Switch key configuration, conflict handling, live reload.
    void stageSwitch() {
        // Modifier superset of Shift+Space must not be swallowed.
        if (sendSpaceWith(context_, true, true, false)) {
            fail("Shift+Ctrl+Space was swallowed as a switch key");
            return;
        }
        accepted_ = sendChar(context_, 'a') && accepted_;
        if (preedit() != "あ") {
            fail("conflict key changed input mode: '" + preedit() + "'");
            return;
        }
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        if (preedit() != "") {
            fail("switch conflict cleanup failed");
            return;
        }
        // Shift+Space -> Direct; letter passes through.
        if (!sendSpaceWith(context_, true, false, false)) {
            fail("Shift+Space was not handled from composing");
            return;
        }
        if (sendChar(context_, 'b') || preedit() != "") {
            fail("Direct mode did not pass letter through");
            return;
        }
        // Shift+Space -> back to Composing.
        if (!sendSpaceWith(context_, true, false, false)) {
            fail("Shift+Space was not handled from direct");
            return;
        }
        accepted_ = sendChar(context_, 'a') && accepted_;
        if (preedit() != "あ") {
            fail("composing did not resume after switch key: '" + preedit() +
                 "'");
            return;
        }
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        accepted_ = sendNamed(context_, "Escape") && accepted_;

        const std::string path = configPath();
        if (path.empty()) {
            fail("GLINT_IME_CONFIG missing for reload test");
            return;
        }
        originalConfig_ = readFile(path);
        writeSwitchKeys(path, "switch_keys = [\"Ctrl+Alt+Space\"]");
        waitFor([this] { stageSwitchReloadCheck(); }, 700'000);
    }

    void stageSwitchReloadCheck() {
        // Old Shift+Space no longer switches; it passes through and mode stays.
        if (sendSpaceWith(context_, true, false, false)) {
            fail("old Shift+Space still handled after reload");
            return;
        }
        accepted_ = sendChar(context_, 'a') && accepted_;
        if (preedit() != "あ") {
            fail("mode changed after removed switch key: '" + preedit() + "'");
            return;
        }
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        accepted_ = sendNamed(context_, "Escape") && accepted_;

        // New Ctrl+Alt+Space toggles Direct and back.
        if (!sendSpaceWith(context_, false, true, true)) {
            fail("new Ctrl+Alt+Space not handled after reload");
            return;
        }
        if (sendChar(context_, 'b') || preedit() != "") {
            fail("Direct mode after new switch key did not pass through");
            return;
        }
        if (!sendSpaceWith(context_, false, true, true)) {
            fail("new Ctrl+Alt+Space not handled from direct");
            return;
        }
        accepted_ = sendChar(context_, 'a') && accepted_;
        if (preedit() != "あ") {
            fail("composing did not resume with new switch key");
            return;
        }
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        accepted_ = sendNamed(context_, "Escape") && accepted_;

        const std::string path = configPath();
        {
            std::ofstream file(path, std::ios::trunc);
            file << originalConfig_;
        }
        waitFor([this] { stageSwitchAfterRestore(); }, 700'000);
    }

    void stageSwitchAfterRestore() {
        // Ctrl+Alt+Space now passes through again.
        if (sendSpaceWith(context_, false, true, true)) {
            fail("Ctrl+Alt+Space still handled after restore");
            return;
        }
        accepted_ = sendChar(context_, 'a') && accepted_;
        if (preedit() != "あ") {
            fail("mode changed after config restore");
            return;
        }
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        // Shift+Space works again.
        if (!sendSpaceWith(context_, true, false, false)) {
            fail("Shift+Space not restored after config restore");
            return;
        }
        if (sendChar(context_, 'b') || preedit() != "") {
            fail("Direct mode after restore did not pass through");
            return;
        }
        if (!sendSpaceWith(context_, true, false, false)) {
            fail("Shift+Space not handled from direct after restore");
            return;
        }
        accepted_ = sendChar(context_, 'a') && accepted_;
        if (preedit() != "あ") {
            fail("composing did not resume after restore");
            return;
        }
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        std::cout << "GLINT_TEST_SWITCH_RELOAD=PASS\n" << std::flush;
        stageProtected();
    }

    // 6. Protected / password field passthrough and state reset.
    void stageProtected() {
        // Uncommitted preedit must be discarded when entering a password field.
        accepted_ = type(context_, "kyo") && accepted_;
        if (preedit() != "きょ") {
            fail("protected: setup preedit was '" + preedit() + "'");
            return;
        }
        auto *icContext = context();
        if (!icContext) {
            fail("protected: missing input context");
            return;
        }
        const auto flags = icContext->capabilityFlags();
        icContext->setCapabilityFlags(fcitx::CapabilityFlag::Password);

        const bool acceptedA = sendChar(context_, 'a');
        if (acceptedA || preedit() != "" || candidateList()) {
            icContext->setCapabilityFlags(flags);
            fail("password input was intercepted");
            return;
        }
        if (sendNamed(context_, "space") || sendNamed(context_, "Return") ||
            sendNamed(context_, "Escape") || preedit() != "") {
            icContext->setCapabilityFlags(flags);
            fail("password field keys were not passed through");
            return;
        }
        icContext->setCapabilityFlags(flags);

        // Switching back to normal input: composing works; toggle Direct.
        if (!sendSpaceWith(context_, true, false, false)) {
            fail("switch key not handled after leaving protected field");
            return;
        }
        if (sendChar(context_, 'b') || preedit() != "") {
            fail("direct mode did not pass through after protected field");
            return;
        }
        if (!sendSpaceWith(context_, true, false, false)) {
            fail("switch key failed after protected field");
            return;
        }
        accepted_ = sendChar(context_, 'a') && accepted_;
        if (preedit() != "あ") {
            fail("composing did not resume after protected field: '" + preedit() +
                 "'");
            return;
        }
        std::cout << "GLINT_TEST_SWITCH_KEY=Shift+Space\n" << std::flush;
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        accepted_ = sendNamed(context_, "Escape") && accepted_;
        if (preedit() != "") {
            fail("protected cleanup failed");
            return;
        }
        std::cout << "GLINT_TEST_PROTECTED=PASS\n" << std::flush;
        stageFocus();
    }

    // 7. Focus movement preserves uncommitted preedit per input context.
    void stageFocus() {
        accepted_ = type(context_, "kyo") && accepted_;
        if (preedit() != "きょ") {
            fail("focus: setup preedit was '" + preedit() + "'");
            return;
        }
        hasContext2_ = true;
        context2_ = frontend_->call<fcitx::ITestFrontend::createInputContext>(
            "glint-ime-isolated-test2");
        waitFor([this] { stageFocusToSecond(); }, 50'000);
    }

    void moveFocus(fcitx::ICUUID fromUuid, fcitx::ICUUID toUuid) {
        auto *from = contextOf(fromUuid);
        auto *to = contextOf(toUuid);
        if (from && from->hasFocus()) {
            from->focusOut();
        }
        if (to && !to->hasFocus()) {
            to->focusIn();
        }
    }

    void stageFocusToSecond() {
        moveFocus(context_, context2_);
        waitFor([this] { stageFocusInSecond(); }, 50'000);
    }

    void stageFocusInSecond() {
        if (preedit(context_) != "") {
            fail("focus: old context panel was not hidden on focus out: '" +
                 preedit(context_) + "'");
            return;
        }
        accepted_ = type(context2_, "ha") && accepted_;
        if (preedit(context2_) != "は") {
            fail("focus: second context preedit was '" + preedit(context2_) +
                 "'");
            return;
        }
        moveFocus(context2_, context_);
        waitFor([this] { stageFocusBack(); }, 50'000);
    }

    void stageFocusBack() {
        if (preedit(context_) != "きょ") {
            fail("focus: uncommitted preedit was lost on focus return: '" +
                 preedit(context_) + "'");
            return;
        }
        if (preedit(context2_) != "") {
            fail("focus: second context panel not hidden: '" +
                 preedit(context2_) + "'");
            return;
        }
        accepted_ = sendChar(context_, 'u') && accepted_;
        if (preedit() != "きょう") {
            fail("focus: continuation produced '" + preedit() + "'");
            return;
        }
        accepted_ = sendNamed(context_, "space") && accepted_;
        waitCandidates(0, [this] { stageFocusCommit(); });
    }

    void stageFocusCommit() {
        auto list = candidateList();
        if (!list || list->size() == 0) {
            fail("focus: no candidates after resumed conversion");
            return;
        }
        if (preedit() != "きょう") {
            fail("focus: preedit not preserved during conversion: '" + preedit() +
                 "'");
            return;
        }
        const std::string expected = list->candidate(0).text().toString();
        expectCommit_ = expected;
        frontend_->call<fcitx::ITestFrontend::pushCommitExpectation>(expected);
        accepted_ = sendNamed(context_, "Return") && accepted_;
        waitFor([this] { stageFocusCommitDone(); }, 40'000);
    }

    void stageFocusCommitDone() {
        if (preedit() != "" || candidateList()) {
            fail("focus: panel not cleared after commit");
            return;
        }
        // The second context's own uncommitted preedit is also retained.
        moveFocus(context_, context2_);
        waitFor([this] { stageFocusSecondReturn(); }, 50'000);
    }

    void stageFocusSecondReturn() {
        if (preedit(context2_) != "は") {
            fail("focus: second context preedit lost: '" + preedit(context2_) +
                 "'");
            return;
        }
        accepted_ = sendNamed(context2_, "Escape") && accepted_;
        accepted_ = sendNamed(context2_, "Escape") && accepted_;
        std::cout << "GLINT_TEST_COMMIT_FOCUS=" << expectCommit_ << '\n'
                  << std::flush;
        std::cout << "GLINT_TEST_FOCUS_KEEP=PASS\n" << std::flush;
        finish();
    }

    fcitx::Instance *instance_;
    fcitx::AddonInstance *frontend_ = nullptr;
    fcitx::ICUUID context_{};
    fcitx::ICUUID context2_{};
    bool accepted_ = true;
    bool failed_ = false;
    bool hasContext_ = false;
    bool hasContext2_ = false;
    std::string expectCommit_;
    std::string originalConfig_;
    std::vector<std::unique_ptr<fcitx::EventSourceTime>> timers_;
};

class Factory final : public fcitx::AddonFactory {
public:
    fcitx::AddonInstance *create(fcitx::AddonManager *manager) override {
        return new GlintTestDriver(manager);
    }
};

} // namespace

FCITX_ADDON_FACTORY(Factory)

/*
 * Glint IME v0.1 — sole C ABI surface (crates/glint-ffi).
 *
 * Threading: all session functions except glint_session_free must be called
 * from the UI/event-loop thread of one session. Conversion runs on a worker
 * thread inside the library; glint_session_key() and glint_session_poll()
 * never block on inference. glint_session_poll() must be called periodically
 * from the Fcitx5 event loop (timer/IO watcher).
 *
 * Strings: every returned `char *` is UTF-8 and owned by the caller. Free it
 * with glint_string_free(). A NULL return means "no value / unavailable".
 * Input strings are UTF-8 and borrowed only for the duration of the call.
 *
 * Panics at the Rust FFI boundary are caught and converted to error codes or
 * NULL results in unwind-enabled builds.
 */
#ifndef GLINT_IME_GLINT_H
#define GLINT_IME_GLINT_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define GLINT_ABI_VERSION 1

typedef struct GlintSession GlintSession;
typedef struct GlintDictionary GlintDictionary;

/*
 * Process-wide dictionary pack cache. Preload may start a cancelable
 * background loader that is superseded by newer state generations and keeps at
 * most one loader executing at a time. Free is panic-safe and never waits for
 * loader completion; shutdown cancels and joins outstanding loaders (call on
 * addon unload), after which a later preload/reload is safe.
 */
GlintDictionary *glint_dictionary_preload(void);
void glint_dictionary_free(GlintDictionary *dictionary);
void glint_dictionary_shutdown(void);

/* Generic status codes (negative values are also used by key/cancel). */
#define GLINT_OK 0
#define GLINT_ERR_INVALID_ARGUMENT 1
#define GLINT_ERR_PANIC 2
#define GLINT_ERR_CONFIG 3
#define GLINT_ERR_NOT_FOUND 4
#define GLINT_ERR_UNAVAILABLE 5

/* Input mode (glint_session_set_mode / get_mode). */
#define GLINT_MODE_OFF 0
#define GLINT_MODE_DIRECT 1
#define GLINT_MODE_COMPOSING 2
#define GLINT_MODE_CONVERTING 3

/* Classification (glint_session_classify / classify_pointer). */
#define GLINT_CLASS_OFF 0
#define GLINT_CLASS_DIRECT 1
#define GLINT_CLASS_COMPOSING 2
#define GLINT_CLASS_CONVERTING 3
#define GLINT_CLASS_PROTECTED 4

/* Modifier bit mask for glint_session_key. */
#define GLINT_MOD_SHIFT 1u
#define GLINT_MOD_CTRL 2u
#define GLINT_MOD_ALT 4u
#define GLINT_MOD_SUPER 8u

/* Key result: pass the event through to the application, or consume it. */
#define GLINT_KEY_PASSTHROUGH 0
#define GLINT_KEY_HANDLED 1

/* Poll event flags. */
#define GLINT_EVENT_CANDIDATES 1u
#define GLINT_EVENT_FALLBACK 2u
#define GLINT_EVENT_STALE_DISCARDED 4u
#define GLINT_EVENT_COMMIT 8u

/* Library metadata. Returned pointers are static. */
int glint_abi_version(void);
const char *glint_version(void);
const char *glint_error_string(int code);

/*
 * Session lifecycle.
 * config_path may be NULL or empty to use
 * $XDG_CONFIG_HOME/glint-ime/config.toml (or the HOME fallback). Returns NULL
 * on allocation/config parse failure. Session creation never opens the
 * Mitsume model; the worker loads it lazily so the UI thread is not blocked.
 */
GlintSession *glint_session_new(const char *config_path);
void glint_session_free(GlintSession *session);

/* Reload config from config_path (NULL/empty = default path). Returns
 * GLINT_OK or GLINT_ERR_CONFIG / GLINT_ERR_INVALID_ARGUMENT; on error the old
 * config stays active. */
int glint_session_reload_config(GlintSession *session, const char *config_path);

/*
 * Key input. `key` is a key name ("space", "enter", "escape", "backspace",
 * "up", "down", "left", "right", "tab", "delete", "home", "end") or
 * one UTF-8 character. Left/Right/Home/End/Delete edit within an active
 * composition at the cursor; Backspace/character insertion edits at the
 * cursor when it is not at the end. `modifiers` is a GLINT_MOD_* bit mask.
 * `now_ms` is a caller-supplied monotonic millisecond clock used for deadlines.
 * Returns GLINT_KEY_HANDLED, GLINT_KEY_PASSTHROUGH, or a negative error code.
 * Non-blocking: conversion is queued on the worker thread.
 */
int glint_session_key(GlintSession *session, const char *key, uint32_t modifiers,
                      uint64_t now_ms);

/* Non-blocking poll. Returns GLINT_EVENT_* bits (0 if nothing new) or a
 * negative error code. Applies results only when generation is current and
 * deadline has not expired; stale/expired backend results are discarded. */
int glint_session_poll(GlintSession *session, uint64_t now_ms);

/* Classification of the current input context. */
uint32_t glint_session_classify(const GlintSession *session);
/* Classification hook for client context pointers (pass NULL; reserved for
 * future context classification). Currently returns the session class. */
uint32_t glint_session_classify_pointer(const GlintSession *session,
                                        const void *context_ptr);

/* Protected input (password/sensitive field). While protected all key events
 * pass through untouched, composition is cleared and history is skipped. */
int glint_session_set_protected(GlintSession *session, int protected_flag);

/* Mode switching (Off/Direct/Composing). */
int glint_session_set_mode(GlintSession *session, int mode);
int glint_session_get_mode(const GlintSession *session);

/* Update left context (surrounding text before the cursor) for conversion. */
int glint_session_set_context(GlintSession *session, const char *context);

/* Selection state. */
int glint_session_select(GlintSession *session, size_t index);
size_t glint_session_selected_index(const GlintSession *session);

/* Candidate list access. Strings are owned by caller (glint_string_free). */
size_t glint_session_candidate_count(const GlintSession *session);
char *glint_session_candidate_surface(const GlintSession *session, size_t index);
char *glint_session_candidate_reading(const GlintSession *session, size_t index);
char *glint_session_candidate_source(const GlintSession *session, size_t index);
double glint_session_candidate_score(const GlintSession *session, size_t index);

/* Exact switch-key matching for the UI layer. Returns 1 when `key` +
 * `modifiers` exactly matches a configured, sanitized switch key, 0 otherwise.
 * Superset/modifier-ambiguous and unmodified conflicting keys are rejected so
 * application input is never swallowed accidentally. */
int glint_session_is_switch_key(const GlintSession *session, const char *key,
                                uint32_t modifiers);

/* Composition editing cursor state (raw key characters, 0..raw_len). */
size_t glint_session_cursor(const GlintSession *session);
/* Cursor position in the current preedit as a UTF-8 byte offset, or -1 when
 * no preedit is displayed. */
int glint_session_preedit_cursor(const GlintSession *session);

int glint_session_preview_count(const GlintSession *session);
int glint_session_preview_delay_ms(const GlintSession *session);

/* Request unselected conversion candidates while composing at the end. */
int glint_session_preview(GlintSession *session, uint64_t now_ms);

/* Non-zero while an asynchronous conversion is still pending (worker queued
 * or converting without candidates yet). Used by the addon to run its poll
 * timer only while there is work. */
int glint_session_has_pending_work(const GlintSession *session);

/* Session metadata/diagnostics. Returned strings are owned by caller. */
char *glint_session_layout(const GlintSession *session);
char *glint_session_theme_id(const GlintSession *session);
int glint_session_config_warning_count(const GlintSession *session);
char *glint_session_config_warning(const GlintSession *session, size_t index);

/* Current preedit (kana+pending, or restored original raw keys after cancel). */
char *glint_session_preedit(const GlintSession *session);

/* Confirm the selected candidate / current preedit. Stores the committed
 * string for glint_session_take_commit(); returns GLINT_OK or error. Explicit
 * user action only; never called automatically by conversion. */
int glint_session_commit_selected(GlintSession *session);
/* Flush on reset or IM change without recording an explicit selection. */
int glint_session_commit_implicit(GlintSession *session);
/* Take and clear the pending committed string; NULL if none. */
char *glint_session_take_commit(GlintSession *session);

/* Cancel conversion/composition. First cancel restores the original raw keys
 * in preedit; a second cancel clears the composition. Returns 1 if a cancel
 * was applied, 0 if nothing to cancel, or a negative error code. */
int glint_session_cancel(GlintSession *session, uint64_t now_ms);

/* Monotonic conversion generation (for diagnostics/tests). */
uint64_t glint_session_generation(const GlintSession *session);

/* Configured switch keys (e.g. "Shift+Space"), for UI key matching. */
int glint_session_switch_key_count(const GlintSession *session);
char *glint_session_switch_key(const GlintSession *session, size_t index);

/*
 * Minimal W1 theme surface (full theme packs land in W5): resolve an id
 * ("auto" or explicit) and deterministically export an Fcitx5 classicui
 * directory (theme.conf). Returned strings are allocated.
 */
char *glint_theme_resolve(const char *theme_id);
char *glint_theme_export_fcitx5(const char *theme_id, const char *target_dir);

/* Palette lookups for the standard UI fallback: role is one of "background",
 * "foreground", "accent", "highlight", "border", "selection", "selection_text". Returned string is an
 * allocated #rrggbb value, or NULL for an unknown role. */
char *glint_theme_color(const char *theme_id, const char *role);

/* Glint glow parameters (120..180 ms, low intensity, disableable). Settings are
 * read from the [theme] section of $GLINT_IME_CONFIG / XDG config and may be
 * overridden by GLINT_GLOW_ENABLED, GLINT_GLOW_DURATION_MS,
 * GLINT_GLOW_INTENSITY and GLINT_REDUCE_MOTION. */
int glint_theme_glow_enabled(const char *theme_id);
int glint_theme_glow_duration_ms(const char *theme_id);
double glint_theme_glow_intensity(const char *theme_id);
double glint_glow_alpha(uint64_t elapsed, uint16_t duration, double intensity);
int glint_theme_motion_reduced(void);
int glint_theme_can_animate(int motion_reduced, const char *theme_id);

/* Free strings returned by this library. */
void glint_string_free(char *string);

#ifdef __cplusplus
}
#endif

#endif /* GLINT_IME_GLINT_H */

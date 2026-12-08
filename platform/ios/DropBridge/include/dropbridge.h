#ifndef DROPMOBILE_H
#define DROPMOBILE_H
#include <stdint.h>

/// Starts the embedded daemon; returns JSON: {"managementUrl","token","dataDir"}.
/// Free with dropbridge_free_string().
char *dropbridge_start(const char *data_dir, uint16_t port);
void dropbridge_free_string(char *value);
/// Actual loopback URL with token, or empty string when not started.
char *dropbridge_management_url(void);
/// JSON array of readable transfer sources (includes local_path when staged).
char *dropbridge_sources_json(void);
void *dropbridge_retain_source(const char *id);
void dropbridge_release_source(void *handle);
/// Registers JSON array of security-scoped URIs; returns JSON array of IDs.
char *dropbridge_enqueue_uris(const char *uris_json);
/// Bounded native staging: begin -> append chunks -> finish -> source ID.
char *dropbridge_stage_begin(const char *name, uint64_t size);
char *dropbridge_stage_append(const char *id, const uint8_t *bytes, uintptr_t len);
char *dropbridge_stage_finish(const char *id);
char *dropbridge_stage_abort(const char *id);
void dropbridge_stop(void);
#endif

/*
 * Embeds NUL-separated UTF-8 texts from stdin with a local GGUF embedding model through chorus-llm.
 * Writes one record per text, in input order: a uint32 dimension, then that many float32s.
 * A text the model rejects (too long for its context, say) gets dimension 0 and a line on stderr.
 * Usage: chorus-embed <model.gguf> [tokens per text]
 */
#include <chorus_c/chorus_c.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* Eight texts share one batch; more did not embed faster on an M1 Pro. */
#define CONCURRENCY 8
#define DEFAULT_TOKENS_PER_TEXT 1024
/* Chorus admits at most 256 outstanding jobs, so texts go in rounds below that. */
#define ROUND 128

typedef struct {
    char** items;
    size_t count;
} texts;

typedef struct {
    float* values;
    size_t count;
} vector;

static void die(const char* what, const char* detail) {
    fprintf(stderr, "chorus-embed: %s%s%s\n", what, detail ? ": " : "", detail ? detail : "");
    exit(1);
}

static texts read_texts(FILE* in) {
    texts out = {0};
    size_t capacity = 0;
    char* record = NULL;
    size_t record_capacity = 0;
    ssize_t length;
    while ((length = getdelim(&record, &record_capacity, '\0', in)) > 0) {
        if (record[length - 1] == '\0') length--;
        if (out.count == capacity) {
            capacity = capacity ? capacity * 2 : 64;
            out.items = realloc(out.items, capacity * sizeof *out.items);
        }
        out.items[out.count++] = strndup(record, (size_t)length);
    }
    free(record);
    return out;
}

static chorus_runtime* load_model(const char* path, int64_t tokens_per_text) {
    chorus_runtime* rt = chorus_runtime_new();
    chorus_options* options = chorus_options_new();
    chorus_options_set_bool(options, "embeddings", true);
    chorus_options_set_int(options, "max_concurrent_requests", CONCURRENCY);
    chorus_options_set_int(options, "context_size", tokens_per_text * CONCURRENCY);
    chorus_options_set_int(options, "n_batch", tokens_per_text * CONCURRENCY);
    chorus_options_set_int(options, "n_ubatch", tokens_per_text * CONCURRENCY);
    chorus_load_result admitted = {0};
    if (chorus_load(rt, CHORUS_PROVIDER_LLAMA, path, options, CHORUS_LOG_ERROR, &admitted) != CHORUS_OK ||
        admitted.error != CHORUS_OK)
        die("load rejected", admitted.message ? admitted.message : chorus_last_error_message(rt));
    chorus_options_free(options);

    for (;;) {
        chorus_wait(rt, 1000000);
        size_t count = 0;
        const chorus_event* events = chorus_poll(rt, &count);
        for (size_t i = 0; i < count; i++) {
            if (events[i].kind == CHORUS_EVENT_MODEL_LOADED) return rt;
            if (events[i].kind == CHORUS_EVENT_MODEL_LOAD_FAILED) die("load failed", events[i].text);
        }
    }
}

static size_t position_of(const chorus_submit_result* submitted, size_t count, chorus_request_id id) {
    for (size_t i = 0; i < count; i++)
        if (submitted[i].error == CHORUS_OK && submitted[i].request_id == id) return i;
    return count;
}

static void embed_round(chorus_runtime* rt, char** items, size_t count, vector* out) {
    chorus_embedding_request requests[ROUND];
    chorus_submit_result submitted[ROUND] = {0};
    for (size_t i = 0; i < count; i++)
        requests[i] = (chorus_embedding_request){items[i], NULL, 0, CHORUS_EXECUTION_SHARED};
    if (chorus_embed_batch(rt, requests, count, submitted) != CHORUS_OK)
        die("submit failed", chorus_last_error_message(rt));

    size_t pending = 0;
    for (size_t i = 0; i < count; i++) {
        if (submitted[i].error == CHORUS_OK) pending++;
        else fprintf(stderr, "chorus-embed: text rejected: %s\n", submitted[i].message);
    }
    while (pending > 0) {
        chorus_wait(rt, 1000000);
        size_t polled = 0;
        const chorus_event* events = chorus_poll(rt, &polled);
        for (size_t e = 0; e < polled; e++) {
            const chorus_event* event = &events[e];
            if (event->kind == CHORUS_EVENT_ENGINE_FAILED) die("engine failed", event->text);
            if (event->kind != CHORUS_EVENT_EMBEDDING && event->kind != CHORUS_EVENT_ERROR) continue;
            size_t i = position_of(submitted, count, event->request_id);
            if (i == count) continue;
            pending--;
            if (event->kind == CHORUS_EVENT_ERROR) {
                fprintf(stderr, "chorus-embed: text failed: %s\n", event->text);
                continue;
            }
            out[i].count = event->embedding_count;
            out[i].values = malloc(event->embedding_count * sizeof(float));
            memcpy(out[i].values, event->embedding, event->embedding_count * sizeof(float));
        }
    }
}

static vector* embed_all(chorus_runtime* rt, texts input) {
    vector* out = calloc(input.count, sizeof *out);
    for (size_t start = 0; start < input.count; start += ROUND) {
        size_t count = input.count - start < ROUND ? input.count - start : ROUND;
        embed_round(rt, input.items + start, count, out + start);
    }
    return out;
}

static void write_vectors(FILE* out, const vector* vectors, size_t count) {
    for (size_t i = 0; i < count; i++) {
        uint32_t dimension = (uint32_t)vectors[i].count;
        fwrite(&dimension, sizeof dimension, 1, out);
        fwrite(vectors[i].values, sizeof(float), vectors[i].count, out);
    }
}

int main(int argc, char** argv) {
    if (argc < 2) die("usage: chorus-embed <model.gguf> [tokens per text]", NULL);
    int64_t tokens_per_text = argc > 2 ? strtoll(argv[2], NULL, 10) : DEFAULT_TOKENS_PER_TEXT;
    texts input = read_texts(stdin);
    if (input.count == 0) return 0;
    chorus_runtime* rt = load_model(argv[1], tokens_per_text);
    vector* vectors = embed_all(rt, input);
    write_vectors(stdout, vectors, input.count);
    chorus_runtime_free(rt);
    return 0;
}

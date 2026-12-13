// Narrow libcurl interface for the Rust checker and download worker.
// The caller supplies the initial URL from a fixed endpoint or checked tag.
#include <curl/curl.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#ifdef __vita__
#include <psp2/net/net.h>
#include <psp2/net/netctl.h>
#include <psp2/sysmodule.h>
#endif

typedef int (*Sink)(void *, const unsigned char *, size_t);
typedef struct {
    CURL *request;
    size_t limit, used;
    Sink sink;
    void *context;
} Transfer;

static size_t receive(char *bytes, size_t width, size_t count, void *ptr) {
    Transfer *t = ptr;
    long status = 0;
    if (width && count > SIZE_MAX / width)
        return 0;
    size_t size = width * count;
    if (curl_easy_getinfo(t->request, CURLINFO_RESPONSE_CODE, &status) != CURLE_OK)
        return 0;
    if (status != 200)
        return size; // never concatenate a redirect body with the VPK
    if (size > t->limit - t->used || !t->sink(t->context, (const unsigned char *)bytes, size))
        return 0;
    t->used += size;
    return size;
}

static int asset_host(const char *url) {
    static const char assets[] = "https://release-assets.githubusercontent.com/";
    static const char objects[] = "https://objects.githubusercontent.com/";
    return url && (!strncmp(url, assets, sizeof assets - 1) ||
                   !strncmp(url, objects, sizeof objects - 1));
}

static int request(Transfer *t, const char *url, struct curl_blob *roots, int download) {
    CURL *c = t->request;
#define OPTION(k, v) if (curl_easy_setopt(c, CURLOPT_##k, v) != CURLE_OK) return 0
    OPTION(CAINFO_BLOB, roots);
    OPTION(SSL_VERIFYPEER, 1L);
    OPTION(SSL_VERIFYHOST, 2L);
    OPTION(SSLVERSION, (long)CURL_SSLVERSION_TLSv1_2);
    OPTION(PROTOCOLS_STR, "https");
    OPTION(HTTP_VERSION, (long)CURL_HTTP_VERSION_1_1);
    OPTION(USERAGENT, "LookingGlass-PSVita");
    OPTION(FOLLOWLOCATION, 0L);
    OPTION(NOSIGNAL, 1L);
    OPTION(TIMEOUT, download ? 240L : 12L);
    OPTION(CONNECTTIMEOUT, download ? 12L : 5L);
    OPTION(LOW_SPEED_LIMIT, 128L);
    OPTION(LOW_SPEED_TIME, 20L);
    OPTION(MAXFILESIZE_LARGE, (curl_off_t)t->limit);
    OPTION(WRITEFUNCTION, receive);
    OPTION(WRITEDATA, t);
    OPTION(URL, url);
    for (unsigned hop = 0; hop <= 2; hop++) {
        long status = 0;
        if (curl_easy_perform(c) != CURLE_OK ||
            curl_easy_getinfo(c, CURLINFO_RESPONSE_CODE, &status) != CURLE_OK)
            return 0;
        if (status == 200)
            return t->used && (!download || t->used == t->limit);
        char *next = NULL;
        if (!download || status < 300 || status >= 400 || t->used ||
            curl_easy_getinfo(c, CURLINFO_REDIRECT_URL, &next) != CURLE_OK ||
            !asset_host(next))
            return 0;
        OPTION(URL, next);
    }
#undef OPTION
    return 0;
}

// At most one worker exists. Release only the network resources we own.
int lg_https(const char *url, const unsigned char *pem, size_t pem_len, int download,
             size_t limit, Sink sink, void *context) {
    int ok = 0;
#ifdef __vita__
    int module = 0, net = 0, ctl = 0, state = 0;
    SceNetInitParam init = {0};
    if (sceSysmoduleIsLoaded(SCE_SYSMODULE_NET) != SCE_SYSMODULE_LOADED) {
        if (sceSysmoduleLoadModule(SCE_SYSMODULE_NET) < 0)
            return 0;
        module = 1;
    }
    init.size = 1024 * 1024;
    init.memory = malloc(init.size);
    if (!init.memory)
        goto cleanup;
    net = sceNetInit(&init) == 0;
    ctl = sceNetCtlInit() == 0;
    if (sceNetCtlInetGetState(&state) < 0 || state != SCE_NETCTL_STATE_CONNECTED)
        goto cleanup;
#endif
    if (curl_global_init(CURL_GLOBAL_DEFAULT) == CURLE_OK) {
        Transfer t = {curl_easy_init(), limit, 0, sink, context};
        if (t.request) {
            struct curl_blob roots = {(void *)pem, pem_len, CURL_BLOB_NOCOPY};
            ok = request(&t, url, &roots, download);
            curl_easy_cleanup(t.request);
        }
        curl_global_cleanup();
    }
#ifdef __vita__
cleanup:
    if (ctl) sceNetCtlTerm();
    if (net && sceNetTerm() < 0)
        return ok; // keep the pool alive if the system still references it
    free(init.memory);
    if (module) sceSysmoduleUnloadModule(SCE_SYSMODULE_NET);
#endif
    return ok;
}

#include <stdarg.h>
#include <stdio.h>

// va_list has a platform-specific ABI and must stay on the C side.
extern void av_log_set_callback(void (*callback)(void *, int, const char *, va_list));
extern int av_log_get_level(void);
extern void kerframe_log_line(void *context, int level, const char *line);

static void log_callback(void *context, int level, const char *format, va_list args) {
    if (level < 0 || level > av_log_get_level() || !format) return;
    char line[4096];
    if (vsnprintf(line, sizeof line, format, args) > 0)
        kerframe_log_line(context, level, line);
}

void kerframe_install_log_callback(void) {
    av_log_set_callback(log_callback);
}

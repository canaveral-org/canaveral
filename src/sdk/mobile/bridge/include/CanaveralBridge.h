#ifndef CANAVERAL_BRIDGE_H
#define CANAVERAL_BRIDGE_H

#include <stddef.h>
#include <stdint.h>

typedef void (*cvl_mobile_completion)(uint64_t id, const uint8_t *bytes, size_t length);
uint64_t cvl_mobile_id(void);
int cvl_mobile_start(uint64_t id, const uint8_t *bytes, size_t length, cvl_mobile_completion completion);
void cvl_mobile_cancel(uint64_t id);
void cvl_mobile_release(uint64_t id);

#endif

/* NFSU1 menu bindings for the browser's virtual game pad on a restored channel.
 *
 * Speed.exe's channel set-up 0x4063a0 (eax = device slot, edi = channel)
 * restores the device's saved bindings (0x41cda0) or else applies the
 * generic defaults 0x4060a0(channel).  The restore brings back the axes,
 * the pedal mode and the in-game table at +0x18, but only the defaults fill
 * the front-end table at +0x98 (buttons and POV directions -> menu actions).
 * Loading a profile (0x41d030 -> 0x4064d0) refills the menu defaults, but a
 * channel set up after a profile is already loaded (a controller found
 * late) keeps an empty menu table: the pad drives races but not the menus.
 *
 * Give such a pad channel the default menu table and keep everything that
 * was restored.  The defaults for the virtual pad come from
 * nfsu1_controller.c (0x406020).  NFSU2_PAD=0 leaves the game as is
 * (the pad does not exist then).
 * No translated game instructions are included. */
#include "cpu.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

uint32_t call_guest(CPU *c, uint32_t fn, int nargs, const uint32_t *args);
uint32_t com_scratch(uint32_t n);
int dipad_guid(uint32_t guid);

#define JOY_SLOTS 0x71d89cu   /* IDirectInputDevice8 *[2] */
#define JOY_WHEEL 0x71d888u   /* uint8_t [2]: device sorted as a wheel */
#define TBL_GAME  0x018u
#define TBL_FE    0x098u
#define AXES      0x244u      /* +0x244 .. +0x26b: axes, signs, flags */

static int pad_log(void){
    static int v = -1;
    if (v < 0){ const char *e = getenv("NFSU2_PAD_LOG"); v = e && *e && *e != '0'; }
    return v;
}

/* Is channel ch driven by our virtual pad?  Asks the device itself
 * (GetDeviceInfo, vtable +0x3c) for its guidInstance. */
static int pad_channel(CPU *c, uint32_t ch){
    if (!ch || !mem_is_committed(ch) || !mem_is_committed(ch + 0x26bu)) return 0;
    uint32_t slot = MR32(ch + 0x130u);
    if (slot > 1u) return 0;
    uint32_t dev = MR32(JOY_SLOTS + 4u * slot);
    if (!dev || MR8(JOY_WHEEL + slot) || !mem_is_committed(dev + 3u)) return 0;
    uint32_t vt = MR32(dev);
    if (!vt || !mem_is_committed(vt + 0x3fu)) return 0;
    static uint32_t ddi;
    if (!ddi) ddi = com_scratch(0x244u);
    MR32(ddi) = 0x244u;
    uint32_t args[2] = { dev, ddi };
    if ((int32_t)call_guest(c, MR32(vt + 0x3cu), 2, args) < 0) return 0;
    return dipad_guid(ddi + 4u);
}

static int fe_table_empty(uint32_t ch){
    for (uint32_t i = 0; i < 32u; i++) if (MR32(ch + TBL_FE + 4u * i)) return 0;
    return 1;
}

static void default_fe_table(CPU *c, uint32_t ch){
    uint8_t game[0x80], axes[0x28];
    memcpy(game, g_mem + ch + TBL_GAME, sizeof game);
    memcpy(axes, g_mem + ch + AXES, sizeof axes);
    uint32_t args[1] = { ch };
    call_guest(c, 0x004060a0u, 1, args);                 /* fills both tables and the axes */
    memcpy(g_mem + ch + TBL_GAME, game, sizeof game);
    memcpy(g_mem + ch + AXES, axes, sizeof axes);
    if (pad_log()) fprintf(stderr, "[pad] nfsu1: default menu bindings on channel 0x%08x (saved bindings had none)\n", ch);
}

extern void __real_sub_004063a0(CPU *);
void __wrap_sub_004063a0(CPU *c){
    uint32_t ch = c->edi;
    int32_t slot = (int32_t)c->eax;          /* < 0: no device, the channel is left as it was */
    __real_sub_004063a0(c);
    if (slot < 0 || !ch || !mem_is_committed(ch) || !mem_is_committed(ch + 0x26bu)) return;
    if (fe_table_empty(ch) && pad_channel(c, ch)) default_fe_table(c, ch);
}

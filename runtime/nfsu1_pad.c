/* NFSU1 default analog layout for the browser's virtual game pad.
 *
 * The pad (nfsu2-web runtime/dinput_pad.c) reports X/Y = left stick,
 * Z = left trigger, Rx/Ry = right stick, Rz = right trigger, with the
 * triggers resting at the minimum (-10000), as two separate pedals.
 *
 * Speed.exe's channel set-up 0x4063a0 (eax = device slot, edi = channel)
 * restores the device's saved bindings (0x41cda0) or else applies the
 * generic defaults 0x4060a0(channel) (also the "reset to default" path,
 * 0x414978).  For a gamepad with 4+ axes that is not one of its two known
 * devices, those defaults bind a single combined pedal to Rz (0x406221):
 *   +0x244 steer axis offset    +0x254 sign  +0x264 on
 *   +0x248 throttle axis offset +0x258 sign  +0x265 on
 *   +0x24c brake axis offset    +0x25c sign  +0x266 on
 *   +0x250 combined pedal axis  +0x260 sign  +0x267, +0x268 on
 * Every frame 0x4074d0 turns each bound axis into a channel byte,
 * 0x7f - trunc(value * -0.0127) * sign (+0x10 throttle, +0x11 brake,
 * +0x12 steer, +0x13 combined).  Our Rz at rest is a fully pressed combined
 * pedal: in game that holds one pedal down, and in the menus it reads as a
 * held direction, so every list scrolls on its own.
 *
 * So for our pad the defaults bind the triggers as separate pedals instead
 * (sign 1: 0 at rest, 254 fully pressed), and a channel restored from a
 * profile with exactly the broken default gets the same repair.  Bindings
 * the player changed are left alone.  A channel restored from a profile
 * also gets the default menu bindings, which the profile does not hold
 * (see default_fe_table).  NFSU2_PAD=0 leaves the game as is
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
#define AX_Z      0x08u       /* DIJOYSTATE2 offsets */
#define AX_RZ     0x14u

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

static void separate_pedals(uint32_t ch, const char *why){
    MR32(ch + 0x248u) = AX_RZ; MR32(ch + 0x258u) = 1u; MR8(ch + 0x265u) = 1u;   /* throttle: right trigger */
    MR32(ch + 0x24cu) = AX_Z;  MR32(ch + 0x25cu) = 1u; MR8(ch + 0x266u) = 1u;   /* brake: left trigger */
    MR8(ch + 0x267u) = 0u; MR8(ch + 0x268u) = 0u;                              /* no combined pedal */
    if (pad_log()) fprintf(stderr, "[pad] nfsu1: triggers as throttle/brake on channel 0x%08x (%s)\n", ch, why);
}

/* the generic defaults' combined pedal on Rz, and no separate pedals */
static int broken_default(uint32_t ch){
    return MR8(ch + 0x267u) && MR8(ch + 0x268u) && MR32(ch + 0x250u) == AX_RZ &&
           !MR8(ch + 0x265u) && !MR8(ch + 0x266u);
}

extern void __real_sub_004060a0(CPU *);
void __wrap_sub_004060a0(CPU *c){
    uint32_t ch = mem_is_committed(c->esp + 7u) ? MR32(c->esp + 4u) : 0u;   /* stdcall (channel) */
    __real_sub_004060a0(c);
    if (pad_channel(c, ch)) separate_pedals(ch, "defaults");
}

/* A restored channel has no menu bindings: 0x41cda0 restores the axes,
 * the pedal mode and the in-game table at +0x18, but only the defaults
 * fill the front-end table at +0x98 (buttons and POV directions -> menu
 * actions).  So once a profile holds the pad's bindings, the pad drives
 * races but not the menus.  Give such a channel the default menu table and
 * keep everything that was restored. */
#define TBL_GAME 0x018u
#define TBL_FE   0x098u
#define AXES     0x244u       /* +0x244 .. +0x26b: axes, signs, flags */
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
    __real_sub_004063a0(c);
    if (!ch || !mem_is_committed(ch) || !mem_is_committed(ch + 0x26bu)) return;
    int empty = fe_table_empty(ch), broken = broken_default(ch);
    if ((empty || broken) && pad_channel(c, ch)){
        if (empty) default_fe_table(c, ch);
        if (broken) separate_pedals(ch, "saved bindings");
    }
}

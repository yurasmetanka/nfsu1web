#!/usr/bin/env python3
"""Compile the actual DirectInput pad and NFSU1 profile adapter with host stubs.

Checks discovery, native bindings and neutral/released inputs, without a browser
or executing the game. Private generated game code is not used by this check.
"""
import argparse
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
HARNESS = r'''
#include "cpu.h"
#include "gamepad.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
uint8_t *g_mem;
uint8_t g_cbits[1u << 15];
static PadState state;
static uint32_t instance;
static unsigned enumerated, fallback;
static unsigned nmessages, last_message, last_key, last_char;
static float motor_strong, motor_weak;
void mem_commit(uint32_t p, uint32_t n){ assert((uint64_t)p + n < 8u*1024u*1024u); }
uint32_t com_scratch(uint32_t n){ (void)n; return 0x10000; }
uint32_t com_new_dieffect(void){ return 0x11000; }
uint32_t call_guest(CPU *c, uint32_t fn, int n, const uint32_t *a){
    (void)c; assert(fn == 0x1234 && n == 2); instance = a[0]; enumerated++; return 1;
}
void gamepad_init(void){}
int gamepad_read(PadState *s){ *s = state; return s->connected; }
int gamepad_rumble_ok(void){ return state.connected; }
void gamepad_rumble(float strong, float weak){ motor_strong = strong; motor_weak = weak; }
int gamepad_env_flag(const char *name, int dflt){
    const char *v = getenv(name); return v ? strcmp(v, "off") && strcmp(v, "0") : dflt;
}
void win32_post_message(uint32_t m, uint32_t w, uint32_t l){
    (void)l; nmessages++; last_message = m; last_key = w;
    if (m == 0x102) last_char = w;
}
const char *autotest_screen(void){ return ""; }
void sub_005b81b0_orig(CPU *c){ (void)c; abort(); }
void sub_00407750_orig(CPU *c){ (void)c; abort(); }
void __real_sub_00406020(CPU *c){ fallback++; c->eax = 0; POP32(c->eip); }
void __wrap_sub_00406020(CPU *c);
void __real_sub_0041cf40(CPU *c){ c->eax = 0xaabbccdd; POP32(c->eip); }
void __real_sub_0041d030(CPU *c){ c->ecx = 0x11223344; POP32(c->eip); }
void __wrap_sub_0041cf40(CPU *c);
void __wrap_sub_0041d030(CPU *c);
void __real_sub_00426930(CPU *c){
    c->eax = 0xabcdef01; POP32(c->eip); c->esp += 4;
}
void __wrap_sub_00426930(CPU *c);
int nfsu1_controller_vibration(void);
int dipad_ff_on(void);
int dipad_enum(CPU *, uint32_t, uint32_t, uint32_t, uint32_t);
uint32_t dipad_call(CPU *, uint32_t, const char *, int, const uint32_t *);
uint32_t dipad_effect_call(CPU *, uint32_t, const char *, int, const uint32_t *);
void dipad_created(uint32_t);
static const uint32_t channel = 0x20000, device = 0x30000, output = 0x40000;
static void read_state(void){
    uint32_t a[] = {device, 0x110, output};
    assert(dipad_call(0, device, "GetDeviceState", 3, a) == 0);
}
static void profile(uint32_t ddi){
    CPU c = {0}; c.ecx = ddi; c.esp = 0x1000; c.eax = 0xabcdef00;
    MR32(c.esp) = 0x12345678; MR32(c.esp+4) = channel+0x18; MR32(c.esp+8) = channel+0x98;
    __wrap_sub_00406020(&c);
    assert(c.eip == 0x12345678 && c.esp == 0x1004);
    assert((c.eax & 255) == (ddi == instance));
}
static void physics_step(float speed, float dt){
    CPU c = {0}; c.eax = 0x74000; c.esp = 0x1000;
    MR32(c.esp) = 0x12345678; MRF32(c.esp+4) = dt;
    MRF32(c.eax+0x70) = speed; MRF32(c.eax+0x60) += speed*dt;
    __wrap_sub_00426930(&c);
    assert(c.eip == 0x12345678 && c.esp == 0x1008 && c.eax == 0xabcdef01);
    read_state();
}
int main(int argc, char **argv){
    assert(argc == 3);
    g_mem = calloc(1, 8u*1024u*1024u); assert(g_mem);
    memset(g_cbits, 255, sizeof g_cbits);
    int hotplug = !strcmp(argv[1], "hotplug"), off = !strcmp(argv[1], "off");
    setenv("NFSU2_PAD", argv[1], 1);
    setenv("NFSU2_FF", argv[2], 1);
    assert(nfsu1_controller_vibration() == -1);
    int vibration = !strcmp(argv[2], "on");
    MR32(0x7361b4) = 0x71000;
    CPU init = {0}; init.esp = 0x1000; MR32(init.esp) = 0x24681357;
    __wrap_sub_0041cf40(&init);
    assert(init.eax == 0xaabbccdd && init.eip == 0x24681357 && init.esp == 0x1004);
    assert(nfsu1_controller_vibration() == vibration);
    assert(MR8(0x758978) == vibration && MR8(0x78a385) == vibration && MR8(0x71021) == vibration);
    MR8(0x758970) = !vibration;
    assert(nfsu1_controller_vibration() == !vibration); /* Polling preserves native menu edits. */
    init.esp = 0x1000; __wrap_sub_0041d030(&init);
    assert(init.ecx == 0x11223344 && nfsu1_controller_vibration() == vibration);
    MR32(0x736340) = 1; /* a native front-end screen holds the rescan open */
    dipad_enum(0, 4, 0x1234, 0, 1);
    assert(!enumerated);
    assert(MR32(0x736340) == (off ? 1 : 2));
    dipad_enum(0, 4, 0x1234, 0, 1);
    assert(MR32(0x736340) == (off ? 1 : 2)); /* one reference, however often rescanned */
    state.connected = 1; state.family = PADF_XBOX;
    strcpy(state.name, "Xbox Wireless Controller");
    dipad_enum(0, 4, 0x1234, 0, 1);
    if (off){ assert(!enumerated); puts("PASS: disabled controller stays absent."); return 0; }
    assert(enumerated == 1 && MR32(0x736340) == 1u + hotplug);
    MR32(0x736340) -= 1; /* the screen closes: only our reference may remain */
    assert(MR32(0x736340) == hotplug);
    profile(instance);
    assert(!fallback);
    /* A/B select/back, Start pause, D-pad and stick menu navigation. */
    assert(MR32(channel+0x98) == 0x14);
    assert(MR32(channel+0x9c) == 0x17);
    assert(MR32(channel+0x18+7*4) == 0x0c);
    assert(MR32(channel+0x98+16*4) == 0x11);
    assert(MR32(channel+0x98+17*4) == 0x10);
    assert(MR32(channel+0x98+20*4) == 0x11);
    profile(0x50000); assert(fallback == 1);
    dipad_created(device);
    assert(dipad_ff_on()); /* Website Off does not erase hardware capabilities. */
    /* Create a real DirectInput periodic crash effect and exercise the mixer. */
    MR32(0x72000) = 0x13541c22; MR16(0x72004) = 0x8e33; MR16(0x72006) = 0x11d0;
    const uint8_t tail[] = {0x9a, 0xd0, 0, 0xa0, 0xc9, 0xa0, 0x6e, 0x35};
    memcpy(g_mem+0x72008, tail, 8);
    MR32(0x72100) = 0x38; MR32(0x72108) = 0xffffffff; MR32(0x72110) = 10000;
    MR32(0x7212c) = 16; MR32(0x72130) = 0x72200;
    MR32(0x72200) = 8000; MR32(0x7220c) = 75000;
    uint32_t effect[] = {device, 0x72000, 0x72100, 0x72300, 0};
    assert(dipad_call(0, device, "CreateEffect", 5, effect) == 0);
    uint32_t start[] = {MR32(0x72300), 1, 0};
    assert(dipad_effect_call(0, start[0], "Start", 3, start) == 0);
    read_state();
    assert(motor_strong > (vibration ? 0.79f : -0.01f));
    if (!vibration) assert(motor_strong == 0 && motor_weak == 0);
    MR8(0x758970) = 0; read_state(); assert(motor_strong == 0 && motor_weak == 0);
    MR8(0x758970) = 1; read_state(); assert(motor_strong > 0.79f);
    assert(dipad_effect_call(0, start[0], "Stop", 1, start) == 0);
    /* Use the game's actual requested axis range. */
    MR32(0x60000) = 24; MR32(0x60004) = 16;
    MR32(0x60010) = (uint32_t)-10000; MR32(0x60014) = 10000;
    uint32_t prop[] = {device, 4, 0x60000};
    assert(dipad_call(0, device, "SetProperty", 3, prop) == 0);
    read_state();
    assert((int32_t)MR32(output) == 0);
    assert((int32_t)MR32(output+8) == -10000);
    assert((int32_t)MR32(output+0x14) == -10000);
    assert(MR32(channel+0x258) == 1 && MR32(channel+0x25c) == 1);
    assert(MR32(channel+0x248) == 0x14 && MR32(channel+0x24c) == 8);
    assert(MR8(channel+0x265) == 1 && MR8(channel+0x266) == 1);
    assert(!MR8(channel+0x267) && !MR8(channel+0x268));
    state.axis[PAD_AXIS_RT] = 1; state.axis[PAD_AXIS_LT] = 0.5;
    state.axis[PAD_AXIS_LX] = -0.5;
    state.buttons = (1u << PAD_A) | (1u << PAD_START) | (1u << PAD_DUP);
    read_state();
    assert((int32_t)MR32(output) == -5000);
    assert((int32_t)MR32(output+8) == 0 && (int32_t)MR32(output+0x14) == 10000);
    assert(MR8(output+0x30) == 0x80 && MR8(output+0x37) == 0x80);
    assert(MR8(output+0x3b) == 0x80 && MR8(output+0x3a) == 0);
    assert(MR32(output+0x20) == 0);
    memset(&state, 0, sizeof state);
    read_state();
    assert((int32_t)MR32(output) == 0 && (int32_t)MR32(output+0x14) == -10000);
    assert(MR32(output+0x20) == 0xffffffff && MR32(output+0x24) == 0xffffffff);
    for (unsigned i = 0; i < 12; i++) assert(!MR8(output+0x30+i));
    assert(!nmessages); /* Native menu actions must not also post keystrokes. */
    read_state();
    uint32_t a[] = {device, 0x110, output};
    assert(dipad_call(0, device, "GetDeviceState", 3, a) == (hotplug ? 0x8007001eu : 0));
    dipad_enum(0, 4, 0x1234, 0, 1);
    assert(MR32(0x736340) == hotplug);
    state.connected = 1;
    MR32(0x7363a8) = 0x70000; /* The game's text editor is active. */
    state.buttons = 1u << PAD_A; read_state();
    assert(nmessages == 2 && last_char == 13);
    read_state(); assert(nmessages == 2);
    MR32(0x7363a8) = 0; /* Accept closed the editor before A was released. */
    state.buttons = 0; read_state();
    assert(nmessages == 3 && last_message == 0x101 && last_key == 13);
    MR32(0x7363a8) = 0x70000;
    state.buttons = 1u << PAD_B; read_state();
    assert(nmessages == 5 && last_char == 27);
    state.buttons = 0; read_state(); assert(nmessages == 6);
    state.buttons = 1u << PAD_BACK; read_state(); assert(nmessages == 6);
    /* No wheel effects are playing: actual DirectInput polling must now mix
     * post-physics impacts and slip into the platform's motor commands. */
    MR32(0x74028) = 1; MR32(0x74018) = 0x71000;
    MR32(0x77a920) = 6; MR8(0x758970) = 1;
    /* Native ROAD surface skid thresholds; four grounded, gripping tyres. */
    MRF32(0x6ef2d0+0x94+0x5c) = 5; MRF32(0x6ef2d0+0x94+0x60) = 40;
    MRF32(0x6ef2d0+0x94+0x68) = 2; MRF32(0x6ef2d0+0x94+0x6c) = 200;
    for (unsigned wheel = 0; wheel < 4; wheel++) {
        MR8(0x74350+wheel) = 1; MR32(0x74354+wheel*4) = 1;
    }
    const unsigned cases[][2] = {{1, 60}, {3, 60}, {3, 120}, {3, 240}};
    for (unsigned scenario = 0; scenario < sizeof cases / sizeof cases[0]; scenario++) {
        unsigned hz = cases[scenario][1];
        MR32(0x74028) = cases[scenario][0]; /* physics model, not player identity */
        float dt = 1.f/hz;
        MR32(0x7796a8) = 1; read_state(); MR32(0x7796a8) = 0;
        for (unsigned i = 0; i < 2*hz; i++) physics_step(30, dt);
        assert(motor_strong == 0 && motor_weak == 0);
        for (unsigned i = 1; i <= hz/20; i++) physics_step(30 - 10.f*i/(hz/20), dt);
        assert(motor_strong > 0.9f);
        for (unsigned i = 0; i < hz; i++) physics_step(20, dt);
        assert(motor_strong == 0 && motor_weak == 0);
        for (unsigned i = 1; i <= hz; i++) physics_step(20 - 10.f*i/hz, dt);
        assert(motor_strong == 0 && motor_weak == 0); /* normal braking */
        MR16(0x743b4) = 8192; /* 45 degrees of slip */
        for (unsigned i = 0; i < hz/2; i++) physics_step(10, dt);
        assert(motor_weak > 0.6f && motor_strong > 0.4f && motor_strong < 0.6f);
        MR16(0x743b4) = 0;
        for (unsigned i = 0; i < hz; i++) physics_step(10, dt);
        assert(motor_strong == 0 && motor_weak == 0); /* grip recovered */
        MR32(0x7796a8) = 1; read_state(); MR32(0x7796a8) = 0;
        /* Stationary burnout: wheel slip, with no body speed or heading slip. */
        MRF32(0x74374) = 30;
        for (unsigned i = 0; i < 2*hz; i++) physics_step(0, dt);
        assert(motor_strong > 0.45f && motor_weak > 0.65f);
        MRF32(0x74374) = 3; /* native spin threshold, below skid threshold */
        for (unsigned i = 0; i < hz; i++) physics_step(0, dt);
        assert(motor_strong > 0.27f && motor_weak > 0.4f);
        MR32(0x74028) = 0; /* parked, with stale wheel-slip/contact values */
        for (unsigned i = 0; i < hz; i++) physics_step(0, dt);
        assert(motor_strong == 0 && motor_weak == 0);
        MR32(0x74028) = cases[scenario][0]; MRF32(0x74374) = 30;
        memset(g_mem+0x74350, 0, 4); /* same spinning wheels, airborne */
        for (unsigned i = 0; i < hz; i++) physics_step(0, dt);
        assert(motor_strong == 0 && motor_weak == 0);
        MRF32(0x74374) = 0;
        memset(g_mem+0x74350, 1, 4);
        for (unsigned i = 0; i < hz; i++) physics_step(0, dt);
        assert(motor_strong == 0 && motor_weak == 0); /* stationary, no slip */
        MR32(0x7796a8) = 1; read_state();
        assert(motor_strong == 0 && motor_weak == 0);
        MR32(0x7796a8) = 0; MR16(0x743b4) = 0;
    }
    for (unsigned i = 0; i < 240; i++) physics_step(30, 1.f/120);
    MRF32(0x74060) += 1000; physics_step(10, 1.f/120);
    assert(motor_strong == 0 && motor_weak == 0); /* teleport/reset */
    MR32(0x74018) = 0x73000; /* AI belongs to a different player object. */
    for (unsigned i = 0; i < 240; i++) physics_step(30, 1.f/120);
    physics_step(10, 1.f/120); assert(motor_strong == 0 && motor_weak == 0);
    MR32(0x74018) = 0x71000; MR8(0x758970) = 0;
    for (unsigned i = 0; i < 240; i++) physics_step(30, 1.f/120);
    physics_step(10, 1.f/120); assert(motor_strong == 0 && motor_weak == 0);
    puts("PASS: impacts, drift and stationary burnout reach the motor mixer with models 1/3 at 60/120/240 Hz; recovered grip, airborne wheelspin, braking, pause, resets, AI and vibration Off stay quiet (host stubs; no gameplay).");
    puts("PASS: controller input, website/native vibration synchronization and actual DirectInput effect gating (host stubs; no gameplay).");
    free(g_mem); return 0;
}
'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--upstream", type=Path, default=ROOT / "work/upstream/nfsu2-web")
    parser.add_argument("--output-dir", type=Path, default=ROOT / "out/controller-runtime-smoke")
    args = parser.parse_args()
    runtime = args.upstream.resolve() / "runtime"
    output = args.output_dir.resolve()
    output.mkdir(parents=True, exist_ok=True)
    source = output / "controller-runtime.c"
    source.write_text(HARNESS)
    executable = output / "controller-runtime"
    subprocess.run(["clang", "-std=c11", "-D_POSIX_C_SOURCE=200809L", "-O1",
                    "-I", str(runtime), str(source), str(runtime / "dinput_pad.c"),
                    str(ROOT / "runtime/nfsu1_controller.c"), "-o", str(executable)], check=True)
    for mode, vibration in (("on", "on"), ("on", "off"), ("hotplug", "on"), ("off", "off")):
        subprocess.run([str(executable), mode, vibration], check=True)


if __name__ == "__main__":
    main()

/* Native controller defaults for the pinned PC NFSU1 input channel.
 * The upstream DirectInput device is shared; channel offsets and action IDs
 * below belong to NFSU1 (0x406020/0x4060a0/0x4070a0), not NFSU2.
 * Supplies virtual-device defaults and gamepad feedback from local-car
 * physics. Native controller configuration and saved bindings still work.
 */
#include "cpu.h"
#include "gamepad.h"
#include <time.h>

static int vibration_ready;
int nfsu1_controller_vibration(void);
static struct {
    uint32_t car, count;
    double last_host;
    float age, strong, weak, position[3];
    struct { float t, velocity[3], speed; } samples[32];
} feedback;

static double feedback_now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (double)t.tv_sec + (double)t.tv_nsec * 1e-9;
}

static int feedback_active(void) {
    return nfsu1_controller_vibration() == 1 &&
           mem_is_committed(0x77a923u) && MR32(0x77a920u) == 6 &&
           mem_is_committed(0x7796abu) && (int32_t)MR32(0x7796a8u) <= 0;
}

/* NFSU1 stores this preference in the current profile's option block. The
 * frontend menu edits the saved-options byte; the in-race menu also mirrors
 * it into the active player and race-options block. Match those paths so a
 * website choice reaches both menus and the native force-feedback generator.
 */
static void vibration_profile_loaded(void) {
    if (!mem_is_committed(0x758978u) || !mem_is_committed(0x78a3bdu)) return;
    int enabled = gamepad_env_flag("NFSU2_FF", 1);
    for (unsigned player = 0; player < 2; player++) {
        MR8(0x758970u + player * 8u) = (uint8_t)enabled;
        MR8(0x78a385u + player * 0x38u) = (uint8_t)enabled;
        if (!mem_is_committed(0x7361b4u + player * 4u)) continue;
        uint32_t active = MR32(0x7361b4u + player * 4u);
        if (active && active <= GSZ - 0x22u && mem_is_committed(active + 0x21u))
            MR8(active + 0x21u) = (uint8_t)enabled;
    }
    vibration_ready = 1;
    memset(&feedback, 0, sizeof feedback);
}

/* -1 until profile initialization completes. Read the live native option,
 * allowing either in-game menu to change it for the remainder of the session.
 * Do not replay the website's launch preference from this polling function.
 */
int nfsu1_controller_vibration(void) {
    if (!vibration_ready || !mem_is_committed(0x758970u)) return -1;
    return MR8(0x758970u) != 0;
}

void __real_sub_0041cf40(CPU *c);
void __real_sub_0041d030(CPU *c);

/* New/default profile initialization and selected-profile load respectively.
 * The originals retain all parsing, saves and CPU/stack return semantics. */
void __wrap_sub_0041cf40(CPU *c) {
    __real_sub_0041cf40(c);
    vibration_profile_loaded();
}

void __wrap_sub_0041d030(CPU *c) {
    __real_sub_0041d030(c);
    vibration_profile_loaded();
}

void __real_sub_00426930(CPU *c);

static float slip_level(float value, float start, float end) {
    if (!isfinite(value) || !isfinite(start) || !isfinite(end) ||
        start <= 0.f || end < start || value <= start)
        return 0.f;
    return end > start ? fminf(1.f, (value - start)/(end - start)) : 1.f;
}

/* Shared physics output for models 1/3: contact bytes at +0x350 and four
 * two-component tyre-slip vectors at +0x374. The native skid-smoke routine
 * (0x4286a0) normalizes their lengths with the contacted surface's thresholds.
 * Skid thresholds are +0x5c/+0x60; positive wheel-spin thresholds +0x68/+0x6c.
 * Its surface table has 29 records (0x598190), each 0x94 bytes. This detects
 * wheelspin even when the body is stationary; revving alone cannot trigger it.
 */
static float tyre_slip(uint32_t car, unsigned *grounded) {
    float peak = 0.f;
    *grounded = 0;
    uint32_t model = MR32(car + 0x28u);
    if (model != 1 && model != 3) return 0.f; /* parked models retain stale wheel data */
    for (unsigned wheel = 0; wheel < 4; wheel++) {
        if (!MR8(car + 0x350u + wheel)) continue;
        (*grounded)++;
        uint32_t surface = MR32(car + 0x354u + wheel*4u);
        if (!surface || surface >= 29) continue;
        uint32_t record = 0x6ef2d0u + surface*0x94u;
        if (!mem_is_committed(record + 0x6fu)) continue;
        float x = MRF32(car + 0x374u + wheel*8u), y = MRF32(car + 0x378u + wheel*8u);
        if (!isfinite(x) || !isfinite(y)) continue;
        float level = fmaxf(slip_level(hypotf(x, y), MRF32(record + 0x5cu), MRF32(record + 0x60u)),
                            slip_level(x, MRF32(record + 0x68u), MRF32(record + 0x6cu)));
        peak = fmaxf(peak, level);
    }
    return peak;
}

/* PC 1.4's post-physics update: EAX = car, stack = return, float dt.
 * The PC wheel-effect stream can stay silent on crashes and slides. Sample
 * the actual local car here, independently of those optional wheel effects.
 * Position/velocity are world XYZ; Z is vertical. The native drift routine
 * compares atan2(vy, vx) with the 16-bit heading at +0x3b4, in turns.
 */
void __wrap_sub_00426930(CPU *c) {
    uint32_t car = c->eax;
    float dt = MRF32(c->esp + 4u);
    __real_sub_00426930(c);
    if (!car || car > GSZ - 0x3b6u || !mem_is_committed(car) ||
        !mem_is_committed(car + 0x3b5u) ||
        !mem_is_committed(0x7361b7u) || !MR32(0x7361b4u) ||
        MR32(car + 0x18u) != MR32(0x7361b4u)) return;
    /* +0x18 identifies the player. +0x28 selects a physics implementation:
     * local-car setup at 0x422515 chooses model 1 OR 3 via 0x425150.
     * The native wheel generator's model-1 restriction is not a player flag. */
    if (!feedback_active() || !(dt > 0.f && dt <= 0.1f)) {
        memset(&feedback, 0, sizeof feedback);
        return;
    }
    float v[3], p[3], speed2 = 0.f, distance2 = 0.f;
    for (unsigned i = 0; i < 3; i++) {
        v[i] = MRF32(car + 0x70u + i*4u);
        p[i] = MRF32(car + 0x60u + i*4u);
        if (!isfinite(v[i]) || !isfinite(p[i])) {
            memset(&feedback, 0, sizeof feedback);
            return;
        }
        speed2 += v[i]*v[i];
        float d = p[i] - feedback.position[i];
        distance2 += d*d;
    }
    double host = feedback_now();
    float speed = sqrtf(speed2), max_distance = 5.f + 2.f*speed*dt;
    if (feedback.car != car || host - feedback.last_host > 0.15 ||
        distance2 > max_distance*max_distance) {
        memset(&feedback, 0, sizeof feedback);
        feedback.car = car;
    }
    feedback.last_host = host;
    memcpy(feedback.position, p, sizeof p);
    feedback.age += dt;
    feedback.strong *= expf(-dt / 0.16f);
    if (feedback.strong < 0.01f) feedback.strong = 0.f;
    float hit = 0.f;
    if (feedback.age > 1.f) {
        /* Compare a time window rather than one frame. Subtract ordinary
         * braking/turning acceleration; retain abrupt losses and side hits. */
        for (unsigned i = 0; i < 32 && i < feedback.count; i++) {
            float span = feedback.age - feedback.samples[i].t;
            if (!(span > 0.f && span <= 0.06f)) continue;
            float delta2 = 0.f;
            for (unsigned axis = 0; axis < 3; axis++) {
                float d = v[axis] - feedback.samples[i].velocity[axis];
                delta2 += d*d;
            }
            float dv = sqrtf(delta2);
            if (dv >= 60.f) continue; /* resets, not collisions */
            float excess = fmaxf(feedback.samples[i].speed - speed - 20.f*span,
                                 dv - 45.f*span);
            if (excess > hit) hit = excess;
        }
    }
    if (hit > 0.5f) {
        float level = fminf(1.f, 0.25f + hit/4.f);
        feedback.strong = fmaxf(feedback.strong, level);
    }
    unsigned sample = feedback.count++ % 32;
    feedback.samples[sample].t = feedback.age;
    feedback.samples[sample].speed = speed;
    memcpy(feedback.samples[sample].velocity, v, sizeof v);
    float planar = hypotf(v[0], v[1]);
    float heading = MR16(car + 0x3b4u) * (6.28318530718f / 65536.f);
    float slip = fabsf(remainderf(atan2f(v[1], v[0]) - heading, 6.28318530718f));
    if (slip > 1.57079632679f) slip = 3.14159265359f - slip; /* straight reverse */
    unsigned grounded;
    float skid = tyre_slip(car, &grounded), target = 0.f;
    if (feedback.age > 1.f && grounded) {
        if (planar > 4.f && slip > 0.21f)
            target = 0.4f + 0.4f*fminf(1.f, (slip - 0.21f)/0.8f);
        if (skid > 0.f) target = fmaxf(target, 0.4f + 0.4f*skid);
    }
    feedback.weak += (target - feedback.weak) * (1.f - expf(-dt / (target > feedback.weak ? 0.03f : 0.08f)));
    if (feedback.weak < 0.01f) feedback.weak = 0.f;
}

void nfsu1_controller_rumble(float *strong, float *weak) {
    if (!feedback_active() || feedback_now() - feedback.last_host > 0.15) {
        memset(&feedback, 0, sizeof feedback);
    }
    /* Tyre slip needs a distinct low-frequency component as well: a weak-
     * motor-only slide can be masked by the existing steering feedback. */
    *strong = fmaxf(feedback.strong, feedback.weak * 0.7f);
    *weak = fmaxf(feedback.weak, feedback.strong * 0.4f);
}

int dipad_guid(uint32_t guid);
void __real_sub_00406020(CPU *c);

static void controller_defaults(uint32_t channel) {
    /* 16 buttons, then four directions per POV: down, up, left, right. */
    static const uint32_t driving[32] = {
        7, 9, 8, 10, 6, 5, 14, 12, 0, 0, 2, 1, 0, 0, 0, 0,
        2, 1, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
    };
    static const uint32_t frontend[32] = {
        0x14, 0x17, 0x18, 0x23, 0x1b, 0x1c, 0x24, 0x19, 0, 0, 0, 0, 0, 0, 0, 0,
        0x11, 0x10, 0x12, 0x13, 0x11, 0x10, 0x12, 0x13, 0, 0, 0, 0, 0, 0, 0, 0
    };
    for (unsigned i = 0; i < 32; i++) {
        MR32(channel + 0x18u + 4u * i) = driving[i];
        MR32(channel + 0x98u + 4u * i) = frontend[i];
    }
    MR32(channel + 0x244u) = 0x00u; /* steering: left stick X */
    MR32(channel + 0x248u) = 0x14u; /* throttle: right trigger */
    MR32(channel + 0x24cu) = 0x08u; /* brake: left trigger */
    MR32(channel + 0x250u) = 0x14u; /* combined pedal, disabled */
    MR32(channel + 0x254u) = 1u;
    MR32(channel + 0x258u) = 1u;
    MR32(channel + 0x25cu) = 1u;
    MR32(channel + 0x260u) = 1u;
    MR8(channel + 0x264u) = 1;
    MR8(channel + 0x265u) = 1;
    MR8(channel + 0x266u) = 1;
    MR8(channel + 0x267u) = 0;
    MR8(channel + 0x268u) = 0;
}

/* NFSU1 profile lookup: ECX = DIDEVICEINSTANCEA, stack = return, tableA,
 * tableB. It returns AL = 1 for a known device; the caller removes args. */
void __wrap_sub_00406020(CPU *c) {
    uint32_t table = MR32(c->esp + 4u);
    uint32_t frontend = MR32(c->esp + 8u);
    uint32_t channel = table - 0x18u;
    if (c->ecx && dipad_guid(c->ecx + 4u) && table >= 0x18u &&
        frontend == channel + 0x98u && channel <= GSZ - 0x270u &&
        mem_is_committed(channel) && mem_is_committed(channel + 0x26fu)) {
        controller_defaults(channel);
        c->eax = (c->eax & 0xffffff00u) | 1u;
        POP32(c->eip);
        return;
    }
    __real_sub_00406020(c);
}

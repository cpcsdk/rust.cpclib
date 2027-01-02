/* "Lost in a castle", the first demo of Logon System (March 1988), written again in C.

   The logo by Garfield, the eyes, the letters and the movements are those of the original.
   The music and the text are new. There is no assembly, and everything lasts exactly one
   frame: the compiler counts the time. */

#include <cpc/hardware.h>
#include <string.h>

/* ------------------------------------------------------------------ pictures */

#define LOGO_WIDTH 58 /* in bytes */
#define LOGO_HEIGHT 64
#define EYES_WIDTH 65
#define EYES_HEIGHT 45
#define EYES_COLOURS 14

static const u8 logo[] = {
#embed "logo.bin"
};
static const u8 eyes[] = {
#embed "eyes.bin"
};
static const u8 eyes_palette[] = {
#embed "eyes.pal"
};
_Static_assert(sizeof logo == LOGO_WIDTH * LOGO_HEIGHT, "the size of the logo");
_Static_assert(sizeof eyes == EYES_WIDTH * EYES_HEIGHT, "the size of the eyes");

/* The colours of the Gate Array */
enum {
    BLACK = 0x54, BLUE = 0x44, BRIGHT_BLUE = 0x55, RED = 0x5C, MAGENTA = 0x58, MAUVE = 0x5D,
    BRIGHT_RED = 0x4C, PURPLE = 0x45, GREEN = 0x56, CYAN = 0x46, SKY = 0x57, YELLOW = 0x5E,
    PASTEL_BLUE = 0x5F, ORANGE = 0x4E, PASTEL_MAGENTA = 0x4F, BRIGHT_GREEN = 0x52,
    BRIGHT_CYAN = 0x53, PASTEL_GREEN = 0x59, BRIGHT_YELLOW = 0x4A, PASTEL_YELLOW = 0x43,
    WHITE = 0x4B
};

/* The logo changes its colours every 256 frames */
static const u8 logo_palettes[3][3] = {
    {WHITE, BRIGHT_CYAN, SKY},
    {ORANGE, BRIGHT_RED, RED},
    {PASTEL_GREEN, BRIGHT_GREEN, GREEN},
};

/* -------------------------------------------------------------------- curves */

#define PI 12868 /* 4096 is 1 */

/* The cosine of an angle from 0 to 2 PI, by its series. 4096 is 1. */
static i32 cosine(i32 angle)
{
    if (angle > PI) angle = 2 * (i32)PI - angle;
    _Bool negative = angle > PI / 2;
    if (negative) angle = PI - angle;
    i32 square = angle * angle / 4096;
    i32 result = 4096;
    for (i32 n = 8; n > 0; n -= 2) result = 4096 - square * result / 4096 / (n * (n - 1));
    return negative ? -result : result;
}

#define PATH 128        /* frames, for a bar to come back */
#define BAR_HEIGHT 11
#define BAR_LINES 100   /* the lines where the bars move */

#define WAVE 20         /* frames, for the letters to take their shape again */

#define LINE_ADDRESS(y) (0xC000 + (y) / 8 * 80 + (y) % 8 * 2048)
#define LETTER_HEIGHT 14
#define TEXT_LINE 86

static u8 path[PATH];
static u8 wave[WAVE + LETTER_HEIGHT];
static u16 text_lines[LETTER_HEIGHT];

__compile_time void make_curves(void)
{
    for (u8 i = 0; i < PATH; i++) {
        path[i] = 89 * (4096 + cosine(2 * (i32)PI * i / PATH)) / 8192;
    }
    for (u8 i = 0; i < sizeof wave; i++) {
        wave[i] = (8192 + 6 * cosine(2 * (i32)PI * (i % WAVE) / WAVE) / 5) / 4096;
    }
    for (u8 y = 0; y < LETTER_HEIGHT; y++) text_lines[y] = LINE_ADDRESS(TEXT_LINE + y) + 10;
}

/* ---------------------------------------------------------------------- bars */

#define BAR(a, b, c, d, e, f) {a, b, c, d, e, f, e, d, c, b, a}

#define BARS 5
/* From the farthest to the nearest */
static const u8 bars[BARS][BAR_HEIGHT] = {
    BAR(CYAN, GREEN, BRIGHT_GREEN, BRIGHT_GREEN, PASTEL_GREEN, WHITE),
    BAR(RED, YELLOW, ORANGE, ORANGE, BRIGHT_YELLOW, PASTEL_YELLOW),
    BAR(BLUE, BRIGHT_BLUE, MAUVE, SKY, PASTEL_BLUE, BRIGHT_CYAN),
    BAR(RED, BRIGHT_RED, PURPLE, ORANGE, PASTEL_MAGENTA, WHITE),
    BAR(BLUE, MAGENTA, MAUVE, PASTEL_BLUE, PASTEL_MAGENTA, WHITE),
};

static u8 lines[BAR_LINES + 1];
static u8 black[BAR_LINES + 1];

__compile_time void make_black(void)
{
    for (u8 i = 0; i < sizeof black; i++) black[i] = BLACK;
}

static void draw_bars(u8 time)
{
    memcpy(lines, black, sizeof lines);
    const u8 *bar = bars[0];
    for (u8 i = 0; i < BARS; i++) {
        memcpy(lines + path[time % PATH], bar, BAR_HEIGHT);
        bar += BAR_HEIGHT;
        time += 15;
    }
}

/* ---------------------------------------------------------------------- text */

static const u8 font[] = {
#embed "font.bin"
};
#define LETTER_WIDTH 4
#define LETTER_SIZE (LETTER_WIDTH * LETTER_HEIGHT)
static const u8 letters[] = " ABCDEFGHIJKLMNOPQRSTUVWXYZ.?!,':()0123456789";
_Static_assert(sizeof font == (sizeof letters - 1) * LETTER_SIZE, "one picture for each letter");

static const u8 message[] =
    "                HELLO ! THIS DEMO IS TITLED : LOST IN A CASTLE ..... "
    "IT WAS THE FIRST DEMO OF LOGON SYSTEM, IN MARCH 1988. "
    "THE ONE YOU ARE WATCHING HAS BEEN WRITTEN AGAIN FROM SCRATCH ... IN C !      "
    "WHAT ? A DEMO IN C ON AMSTRAD ?     YES, AND WITHOUT A LINE OF ASSEMBLY. "
    "THE CURVES ARE COMPUTED WHILE COMPILING, AND THE COMPILER COUNTS EACH MICROSECOND : "
    "19968 FOR A FRAME, 64 FOR A LINE OF THE RASTERS.      "
    "THE LOGO IS BY GARFIELD. THE EYES, THE LETTERS AND THE MOVEMENTS ARE THOSE OF THE "
    "ORIGINAL (THANK YOU LONGSHOT). THE MUSIC IS NEW.      "
    "BUILT WITH BNDBUILD, CPCC, IMG2CPC AND BASM.          LET'S GO BACK TO THE CASTLE ...   ";

/* Where the picture of each letter is */
static const u8 *text[sizeof message];

__compile_time void make_text(void)
{
    for (u16 i = 0; message[i]; i++) {
        u8 letter = 0;
        while (letters[letter] != message[i]) letter++;
        text[i] = font + letter * LETTER_SIZE;
    }
    text[sizeof message - 1] = NULL;
}

/* The last 64 columns of bytes, written twice to be read from anywhere. In the second
   picture, everything is one pixel more to the left. */
#define RING 64
#define TEXT_WIDTH 62
static u8 rings[2][LETTER_HEIGHT][2 * RING];

static const u8 **next_letter = text;
static u8 letter_column;
static u8 head;
static u8 wave_time;

/* The next column of bytes of the text */
static void add_column(void)
{
    const u8 *from = *next_letter + letter_column;
    u8 *to = rings[0][0] + head;
    for (u8 y = 0; y < LETTER_HEIGHT; y++) {
        u8 both = *from;
        /* the last pixel of the previous one, and the first of this one */
        u8 shifted = (to[RING - 1] << 1 & 0xAA) | (both >> 1 & 0x55);
        to[0] = both;
        to[RING] = both;
        to[sizeof rings[0]] = shifted;
        to[sizeof rings[0] + RING] = shifted;
        to += 2 * RING;
        from += LETTER_WIDTH;
    }
    if (++letter_column == LETTER_WIDTH) {
        letter_column = 0;
        if (!*++next_letter) next_letter = text;
    }
}

static void draw_text(void)
{
    const u8 *ring = rings[0][0] + head + 1;
    const u8 *shift = wave + LETTER_HEIGHT - 1 + wave_time;
    for (u8 y = 0; y < LETTER_HEIGHT; y++) {
        const u8 *from = ring + (*shift >> 1);
        if (*shift & 1) from += sizeof rings[0] + 1;
        memcpy((u8 *)text_lines[y], from, TEXT_WIDTH);
        ring += 2 * RING;
        shift--;
    }
    head = (head + 1) % RING;
    if (++wave_time == WAVE) wave_time = 0;
}

/* --------------------------------------------------------------------- music */

/* Each octave has 12 notes, from C. The A of the fourth one is at 440 Hz. */
#define NOTE(octave, note) (((octave) - 1) * 12 + (note))
enum { C, Cs, D, Ds, E, F, Fs, G, Gs, A, As, B };
#define NOTES NOTE(7, C)

static u16 periods[NOTES];

__compile_time void make_periods(void)
{
    /* the lowest C, in 1/1024: 62500 / 1911 = 32.7 Hz */
    u32 period = 1911ul * 1024;
    for (u8 i = 0; i < NOTES; i++) {
        periods[i] = (period + 512) / 1024;
        /* the next half-tone: divided by the twelfth root of 2 */
        period = period * 1933 / 2048;
    }
}

#define SPEED 6  /* frames for a step */
#define STEPS 128

/* Each chord lasts 16 steps: its lowest note, and the two above */
static const u8 chords[STEPS / 16][3] = {
    {NOTE(4, A), NOTE(5, C), NOTE(5, E)}, {NOTE(4, F), NOTE(4, A), NOTE(5, C)},
    {NOTE(4, G), NOTE(4, B), NOTE(5, D)}, {NOTE(4, E), NOTE(4, Gs), NOTE(4, B)},
    {NOTE(4, A), NOTE(5, C), NOTE(5, E)}, {NOTE(4, D), NOTE(4, F), NOTE(4, A)},
    {NOTE(4, E), NOTE(4, Gs), NOTE(4, B)}, {NOTE(4, A), NOTE(5, C), NOTE(5, E)},
};

/* The steps of a bar where the bass plays, and plays an octave higher */
static const u8 bass[16] = {1, 0, 1, 2, 1, 0, 2, 0, 1, 0, 1, 2, 1, 0, 2, 2};
static const u8 drums[16] = {2, 0, 0, 0, 1, 0, 0, 0, 2, 0, 2, 0, 1, 0, 0, 1};

/* A note every two steps. 0: the previous one continues. */
static const u8 melody[STEPS / 2] = {
    NOTE(5, A), 0, NOTE(5, E), NOTE(5, A), NOTE(6, C), 0, NOTE(5, B), NOTE(5, A),
    NOTE(5, F), 0, 0, NOTE(5, G), NOTE(5, A), 0, NOTE(5, F), 0,
    NOTE(5, G), 0, NOTE(5, D), NOTE(5, G), NOTE(5, B), 0, NOTE(5, A), NOTE(5, G),
    NOTE(5, Gs), 0, 0, NOTE(5, E), NOTE(5, Gs), 0, NOTE(5, B), 0,
    NOTE(6, C), 0, NOTE(5, B), NOTE(5, A), NOTE(6, E), 0, NOTE(6, D), NOTE(6, C),
    NOTE(6, D), 0, NOTE(6, C), NOTE(5, A), NOTE(5, F), 0, NOTE(5, A), 0,
    NOTE(5, B), 0, NOTE(5, Gs), NOTE(5, B), NOTE(6, D), 0, NOTE(5, B), NOTE(5, Gs),
    NOTE(5, A), 0, 0, 0, NOTE(5, E), 0, 0, 0,
};

static u8 step, step_frame;
static u8 bass_volume, chord_note, melody_note, melody_volume, drum_volume;

static void play_note(u8 channel, u8 note)
{
    u16 period = periods[note];
    write_psg(channel, period & 0xFF);
    write_psg(channel + 1, period >> 8);
}

static void play_music(void)
{
    const u8 *chord = chords[step / 16];
    if (!step_frame) {
        u8 now = bass[step % 16];
        if (now) {
            play_note(0, chord[0] - (now == 1 ? 24 : 12));
            bass_volume = 15;
        }
        u8 drum = drums[step % 16];
        if (drum) {
            write_psg(6, drum == 1 ? 8 : 1);
            drum_volume = drum == 1 ? 13 : 9;
        }
        if (!(step & 1) && melody[step / 2]) {
            melody_note = melody[step / 2];
            melody_volume = 30;
            play_note(4, melody_note);
        }
    }
    /* the three notes of the chord, one after the other */
    play_note(2, chord[chord_note]);
    if (++chord_note == 3) chord_note = 0;

    /* the noise is heard with the channel of the chord */
    write_psg(7, drum_volume ? 0x28 : 0x38);
    write_psg(8, bass_volume);
    write_psg(9, drum_volume > 8 ? drum_volume : 8);
    write_psg(10, melody_volume / 2);
    if (bass_volume > 6) bass_volume--;
    if (drum_volume) drum_volume -= drum_volume < 3 ? drum_volume : 3;
    if (melody_volume > 14) melody_volume--;

    if (++step_frame == SPEED) {
        step_frame = 0;
        step = (step + 1) % STEPS;
    }
}

/* -------------------------------------------------------------------- screen */

static u8 *line_address(u8 y)
{
    return (u8 *)LINE_ADDRESS(y);
}

static void draw_pictures(void)
{
    memset(SCREEN, 0, 0x4000);
    const u8 *from = logo;
    for (u8 y = 0; y < LOGO_HEIGHT; y++) {
        memcpy(line_address(y) + 11, from, LOGO_WIDTH);
        from += LOGO_WIDTH;
    }
    from = eyes;
    for (u8 y = 0; y < EYES_HEIGHT; y++) {
        memcpy(line_address(115 + y) + 7, from, EYES_WIDTH);
        from += EYES_WIDTH;
    }
}

#define LINE 64
#define FRAME (312 * LINE)

void main(void) __bare
{
    for (u8 i = 0; i < 16; i++) set_ink(i, BLACK);
    set_background(BLACK);
    /* the firmware may have scrolled the screen */
    write_crtc(12, 0x30);
    write_crtc(13, 0);
    draw_pictures();

    u8 time = PATH - 60;
    u16 frames = 0;
    const u8 *logo_palette = logo_palettes[0];

    /* the first interrupt comes two lines after the vertical synchronisation */
    wait_vsync();
    wait_interrupt();
    disable_interrupts();
    __exact(FRAME) for (;;) {
        /* what remains of the frame is waited here, before the bars */
        __exact(45 * LINE) {
            set_mode(1);
            for (u8 i = 0; i < 3; i++) set_ink(i + 1, logo_palette[i]);
            play_music();
            draw_bars(time);
            time++;
            if (!(u8)++frames) {
                logo_palette += 3;
                if (logo_palette == logo_palettes[3]) logo_palette = logo_palettes[0];
            }
        }
        const u8 *line = lines;
        __exact(LINE) for (u8 y = 0; y < BAR_LINES + 1; y++) set_background(*line++);

        /* between the logo and the text */
        __exact(22 * LINE) {
            set_mode(0);
            for (u8 i = 1; i < EYES_COLOURS; i++) set_ink(i, eyes_palette[i]);
        }
        /* the beam has displayed the text: 142 lines remain, and a little more for the
           colours of the bars to change at the edge of the screen */
        __exact(142 * LINE + 8) {
            add_column();
            draw_text();
        }
    }
}

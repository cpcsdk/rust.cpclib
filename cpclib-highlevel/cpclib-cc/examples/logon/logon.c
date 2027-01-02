/* "Lost in a castle", the first demo of Logon System (March 1988), written again in C.

   The logo by Garfield, the eyes, the letters, the movements and the music are those of the
   original. Only the text is new. There is no assembly in this file: the compiler counts
   the time of what has to be exact. */

#include <cpc/hardware.h>
#include <string.h>

/* ------------------------------------------------------------------ the frame */

constexpr u16 LINE = 64; /* nops, that is microseconds */

/* What is on the screen, in lines from its top. The bars move behind the logo and the text. */
constexpr u8 LOGO_TOP = 0;
constexpr u8 LOGO_HEIGHT = 64;
constexpr u8 TEXT_TOP = 86;
constexpr u8 LETTER_HEIGHT = 14;
constexpr u8 BARS_HEIGHT = 101;
constexpr u8 EYES_TOP = 115;
constexpr u8 EYES_HEIGHT = 45;
constexpr u8 SCREEN_ROWS = 20; /* of characters: the music is below */

/* When things happen, in lines after the interrupt that follows the vertical synchronisation */
constexpr u8 BEFORE_BARS = 46;
constexpr u16 AFTER_BARS = BEFORE_BARS + BARS_HEIGHT;
/* There is an interrupt every 52 lines. The ones that come while they are disabled leave a
   single one that waits. It has to be accepted in the first 32 lines that follow it: after,
   the next ones would be moved. */
constexpr u8 INTERRUPT_LINES = 52;
constexpr u16 INTERRUPTS_AGAIN = 3 * INTERRUPT_LINES + 2;

/* ------------------------------------------------------------------ pictures */

/* in bytes */
constexpr u8 LOGO_LEFT = 11;
constexpr u8 LOGO_WIDTH = 58;
constexpr u8 EYES_LEFT = 7;
constexpr u8 EYES_WIDTH = 65;
constexpr u8 EYES_COLOURS = 14;

static const u8 logo[] = {
#embed "logo.bin"
};
static const u8 eyes[] = {
#embed "eyes.bin"
};
static const u8 eyes_palette[] = {
#embed "eyes.pal"
};
static_assert(sizeof logo == LOGO_WIDTH * LOGO_HEIGHT, "the size of the logo");
static_assert(sizeof eyes == EYES_WIDTH * EYES_HEIGHT, "the size of the eyes");

/* The logo changes its colours every 256 frames */
constexpr u8 LOGO_COLOURS = 3;
constexpr u8 LOGO_PALETTES = 3;
constexpr u8 logo_palettes[LOGO_PALETTES][LOGO_COLOURS] = {
    {GA_BRIGHT_WHITE, GA_BRIGHT_CYAN, GA_SKY_BLUE},
    {GA_ORANGE, GA_BRIGHT_RED, GA_RED},
    {GA_PASTEL_GREEN, GA_BRIGHT_GREEN, GA_GREEN},
};

static void draw_picture(const u8 *from, u8 left, u8 top, u8 width, u8 height)
{
    for (u8 y = top; y < top + height; y++) {
        memcpy(screen_address(left, y), from, width);
        from += width;
    }
}

/* -------------------------------------------------------------------- curves */

/* The numbers with a fraction are multiplied by this one */
constexpr i32 ONE = 4096;
constexpr i32 PI = 12868;

/* The cosine of an angle from 0 to 2 PI, by its series: 1 - x2/2! + x4/4! - x6/6! + x8/8! */
constexpr i32 cosine(i32 angle)
{
    if (angle > PI) angle = 2 * PI - angle;
    bool negative = angle > PI / 2;
    if (negative) angle = PI - angle;
    i32 square = angle * angle / ONE;
    i32 result = ONE;
    for (i32 n = 8; n > 0; n -= 2) result = ONE - square * result / ONE / (n * (n - 1));
    return negative ? -result : result;
}

/* The cosine at the step `i` of a curve that comes back after `steps` */
constexpr i32 wave(u8 i, u8 steps)
{
    return cosine(2 * PI * i / steps);
}

/* ---------------------------------------------------------------------- bars */

constexpr u8 BARS = 5;
constexpr u8 BAR_HEIGHT = 11;
constexpr u8 BAR_DELAY = 15;  /* frames between two bars */
constexpr u8 BAR_PERIOD = 128; /* frames for a bar to come back */
constexpr u8 BAR_MOVE = BARS_HEIGHT - 1 - BAR_HEIGHT; /* the last line stays black */
constexpr u8 BAR_START = 68;

/* The line of a bar at each frame */
static const u8 bar_lines[BAR_PERIOD];

__compile_time void make_bar_lines(void)
{
    for (u8 i = 0; i < BAR_PERIOD; i++) {
        bar_lines[i] = BAR_MOVE * (ONE + wave(i, BAR_PERIOD)) / (2 * ONE);
    }
}

/* From the edge of a bar to its middle, and back */
#define BAR(a, b, c, d, e, f) {a, b, c, d, e, f, e, d, c, b, a}

/* From the farthest to the nearest */
constexpr u8 bars[BARS][BAR_HEIGHT] = {
    BAR(GA_CYAN, GA_GREEN, GA_BRIGHT_GREEN, GA_BRIGHT_GREEN, GA_PASTEL_GREEN, GA_BRIGHT_WHITE),
    BAR(GA_RED, GA_YELLOW, GA_ORANGE, GA_ORANGE, GA_BRIGHT_YELLOW, GA_PASTEL_YELLOW),
    BAR(GA_BLUE, GA_BRIGHT_BLUE, GA_MAUVE, GA_SKY_BLUE, GA_PASTEL_BLUE, GA_BRIGHT_CYAN),
    BAR(GA_RED, GA_BRIGHT_RED, GA_PURPLE, GA_ORANGE, GA_PASTEL_MAGENTA, GA_BRIGHT_WHITE),
    BAR(GA_BLUE, GA_MAGENTA, GA_MAUVE, GA_PASTEL_BLUE, GA_PASTEL_MAGENTA, GA_BRIGHT_WHITE),
};

/* The colour of the background on each line */
static u8 background[BARS_HEIGHT];

static void draw_bars(u8 time)
{
    /* black everywhere: each byte is copied in the next one */
    background[0] = GA_BLACK;
    memcpy(background + 1, background, sizeof background - 1);
    const u8 *bar = bars[0];
    for (u8 i = 0; i < BARS; i++) {
        memcpy(background + bar_lines[time % BAR_PERIOD], bar, BAR_HEIGHT);
        bar += BAR_HEIGHT;
        time += BAR_DELAY;
    }
}

/* ---------------------------------------------------------------------- text */

static const u8 font[] = {
#embed "font.bin"
};
constexpr u8 LETTER_WIDTH = 4; /* bytes */
constexpr u8 LETTER_SIZE = LETTER_WIDTH * LETTER_HEIGHT;
static const u8 letters[] = " ABCDEFGHIJKLMNOPQRSTUVWXYZ.?!,':()0123456789";
static_assert(sizeof font == (sizeof letters - 1) * LETTER_SIZE, "one picture for each letter");

static const u8 message[] =
    "                HELLO ! THIS DEMO IS TITLED : LOST IN A CASTLE ..... "
    "IT WAS THE FIRST DEMO OF LOGON SYSTEM, IN MARCH 1988. "
    "THE ONE YOU ARE WATCHING HAS BEEN WRITTEN AGAIN FROM SCRATCH ... IN C !      "
    "WHAT ? A DEMO IN C ON AMSTRAD ?     YES, AND WITHOUT A LINE OF ASSEMBLY, EXCEPT FOR THE MUSIC. "
    "THE CURVES ARE COMPUTED WHILE COMPILING, AND THE COMPILER COUNTS EACH MICROSECOND : "
    "64 FOR A LINE OF THE RASTERS.      "
    "THE LOGO IS BY GARFIELD. THE EYES, THE LETTERS AND THE MOVEMENTS ARE THOSE OF THE "
    "ORIGINAL (THANK YOU LONGSHOT). THE MUSIC IS STILL THE ONE OF J. DAVE ROGERS, FOR ZYNAPS.      "
    "BUILT WITH BNDBUILD, CPCC, IMG2CPC AND BASM.          LET'S GO BACK TO THE CASTLE ...   ";

/* Where the picture of each letter is */
static const u8 *const text[sizeof message];

__compile_time void make_text(void)
{
    for (u16 i = 0; message[i]; i++) {
        u8 letter = 0;
        while (letters[letter] != message[i]) letter++;
        text[i] = font + letter * LETTER_SIZE;
    }
    text[sizeof message - 1] = NULL;
}

/* The last 64 columns of bytes of the text. Each line of the letters has four times 64 bytes:
   the columns, the same ones again, for any 64 of them that follow each other to be read at
   once, and twice the same picture with everything one pixel more to the left. */
constexpr u8 RING = 64;
constexpr u16 RING_LINE = 4 * RING;
constexpr u8 SHIFTED = 2 * RING;
static u8 ring[LETTER_HEIGHT * RING_LINE];

/* What is displayed */
constexpr u8 TEXT_LEFT = 10;
constexpr u8 TEXT_WIDTH = 62;

static const u8 *const *next_letter = text;
static u8 letter_column;
static u8 head; /* the oldest column, that the next one replaces */

/* In mode 0, a byte is two pixels whose bits are mixed. These give the byte where a pixel has
   taken the other place, and where the place it leaves is 0. */
#define LEFT_FROM_RIGHT(byte) (((byte) & MODE0_RIGHT) << 1)
#define RIGHT_FROM_LEFT(byte) (((byte) & MODE0_LEFT) >> 1)

/* The next column of bytes of the text */
static void add_column(void)
{
    const u8 *from = *next_letter + letter_column;
    u8 *to = ring + head;
    for (u8 y = 0; y < LETTER_HEIGHT; y++) {
        u8 pixels = *from;
        from += LETTER_WIDTH;
        *to = pixels;
        to += RING - 1;
        u8 previous = *to++;
        *to = pixels;
        to += RING;
        /* one pixel to the left: the right one of the previous byte, then the left one of
           this byte */
        u8 shifted = LEFT_FROM_RIGHT(previous) | RIGHT_FROM_LEFT(pixels);
        *to = shifted;
        to += RING;
        *to = shifted;
        to += RING;
    }
    if (++letter_column == LETTER_WIDTH) {
        letter_column = 0;
        if (!*++next_letter) next_letter = text;
    }
    head = (head + 1) % RING;
}

/* The lines of the text are moved to the left, by 1 to 3 pixels. Each one does what the line
   above did one frame before, and it starts again after WAVE frames. */
constexpr u8 WAVE = 20;
static const u16 wave_offsets[WAVE + LETTER_HEIGHT]; /* from a line of `ring` */
static u8 *const text_lines[LETTER_HEIGHT];          /* on the screen */

__compile_time void make_wave(void)
{
    for (u8 i = 0; i < WAVE + LETTER_HEIGHT; i++) {
        u8 pixels = (2 * ONE + 6 * wave(i % WAVE, WAVE) / 5) / ONE;
        wave_offsets[i] = pixels % 2 ? SHIFTED + pixels / 2 + 1 : pixels / 2;
    }
    for (u8 y = 0; y < LETTER_HEIGHT; y++) {
        text_lines[y] = screen_address(TEXT_LEFT, TEXT_TOP + y);
    }
}

static u8 wave_time;

static void draw_text(void)
{
    const u8 *line = ring + head;
    const u16 *offset = wave_offsets + LETTER_HEIGHT - 1 + wave_time;
    u8 *const *to = text_lines;
    for (u8 y = 0; y < LETTER_HEIGHT; y++) {
        fast_copy(*to++, line + *offset--, TEXT_WIDTH);
        line += RING_LINE;
    }
    if (++wave_time == WAVE) wave_time = 0;
}

/* --------------------------------------------------------------------- music */

/* The music of Zynaps, by J. Dave Rogers, as it is in the original demo. It only works at its
   own place: the player in the central memory, and its data in the parts of the screen memory
   that are not displayed, as there are only 20 rows. */
static const u8 player[] = {
#embed "assets/player.bin"
};
#define PLAYER ((u8 *)0x7968)
extern void start_music(void) __at(0x7968) __bare;
extern void play_music(void) __at(0x796E) __bare; /* up to 3600 nops, 1000 most of the time */

constexpr u8 MUSIC_PARTS = 4;
constexpr u16 MUSIC_PART = NEXT_LINE - SCREEN_ROWS * SCREEN_WIDTH;
static const u8 music[] = {
#embed "assets/music.bin"
};
static_assert(sizeof music == MUSIC_PARTS * MUSIC_PART, "the size of the music");
constexpr u8 *music_parts[MUSIC_PARTS] = {
    (u8 *)0xDE40, (u8 *)0xE640, (u8 *)0xEE40, (u8 *)0xF640
};

static void install_music(void) __bare
{
    memcpy(PLAYER, player, sizeof player);
    const u8 *from = music;
    for (u8 i = 0; i < MUSIC_PARTS; i++) {
        memcpy(music_parts[i], from, MUSIC_PART);
        from += MUSIC_PART;
    }
    start_music();
}

/* ---------------------------------------------------------------------- main */

/* The registers of the CRTC */
enum { CRTC_ROWS = 6, CRTC_ADDRESS_HIGH = 12, CRTC_ADDRESS_LOW = 13 };

static void prepare_screen(void)
{
    for (u8 pen = 0; pen < 16; pen++) set_ink(pen, GA_BLACK);
    set_background(GA_BLACK);
    memset(SCREEN, 0, SCREEN_SIZE);
    /* the firmware may have scrolled the screen */
    write_crtc(CRTC_ADDRESS_HIGH, 0x30);
    write_crtc(CRTC_ADDRESS_LOW, 0);
    write_crtc(CRTC_ROWS, SCREEN_ROWS);
    draw_picture(logo, LOGO_LEFT, LOGO_TOP, LOGO_WIDTH, LOGO_HEIGHT);
    draw_picture(eyes, EYES_LEFT, EYES_TOP, EYES_WIDTH, EYES_HEIGHT);
}

/* For the colours of the bars to change out of the screen, in nops */
constexpr u8 RETRACE = 44;

void main(void) __bare
{
    prepare_screen();
    install_music();

    u8 time = BAR_START;
    u8 logo_time = 0;
    const u8 *logo_palette = logo_palettes[0];

    for (;;) {
        /* A `halt`, for each frame to start at the same place: the interrupt that comes two
           lines after the vertical synchronisation */
        wait_vsync();
        wait_interrupt();
        disable_interrupts();

        __exact(BEFORE_BARS * LINE + RETRACE) {
            set_mode(1);
            for (u8 i = 0; i < LOGO_COLOURS; i++) set_ink(i + 1, logo_palette[i]);
            draw_bars(time);
            time++;
            if (!++logo_time) {
                logo_palette += LOGO_COLOURS;
                if (logo_palette == logo_palettes[LOGO_PALETTES]) logo_palette = logo_palettes[0];
            }
            add_column();
        }
        const u8 *colour = background;
        __exact(LINE) for (u8 y = 0; y < BARS_HEIGHT; y++) set_background(*colour++);

        __exact((INTERRUPTS_AGAIN - AFTER_BARS) * LINE) {
            set_mode(0);
            for (u8 i = 1; i < EYES_COLOURS; i++) set_ink(i, eyes_palette[i]);
        }
        enable_interrupts();

        /* The beam is below the text: it can be drawn. This and the music can last what they
           want, up to the end of the frame. */
        draw_text();
        play_music();
    }
}

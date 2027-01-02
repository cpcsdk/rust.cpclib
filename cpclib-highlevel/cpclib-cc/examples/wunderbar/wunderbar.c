/* Wunderbar, a 4K demo by Benediction and Arkos (Revision 2017), written again in C.

   Code: Krusty / Benediction. Music: Targhan / Arkos. This version has the texts, the colours,
   the curves and the movements of the original, without its 4K limit.

   Almost all the effects are "Kefrens bars". The screen is a single line of 96 bytes that is
   displayed again and again: at each line, a small picture is drawn over what is already
   there. The time of a line is 64 nops, and the compiler counts them. */

#include <cpc/firmware.h>
#include <cpc/hardware.h>
#include <string.h>

/* ------------------------------------------------------------------ the frame */

constexpr u8 LINE = 64;           /* nops, that is microseconds */
constexpr u8 EFFECT_LINES = 250;  /* of the 312 of a frame */

/* The line that is displayed, and the other one of the effects that need two. What follows
   the first one always has the colour of the background. */
#define ROW ((u8 *)0xC000)
#define OTHER_ROW ((u8 *)0x8000)
constexpr u8 ROW_WIDTH = 96;
#define BLANK_ROW (ROW + ROW_WIDTH)

/* The registers of the CRTC */
enum {
    CRTC_WIDTH = 1,
    CRTC_RIGHT = 2,
    CRTC_ROWS = 4,
    CRTC_SYNC = 7,
    CRTC_ROW_LINES = 9,
    CRTC_ADDRESS_HIGH = 12,
    CRTC_ADDRESS_LOW = 13
};

/* What the CRTC needs to display an address */
static void display(const u8 *row)
{
    u16 address = (u16)row;
    write_crtc(CRTC_ADDRESS_HIGH, address >> 10 & 0x30 | address >> 9 & 3);
    write_crtc(CRTC_ADDRESS_LOW, address >> 1);
}

/* -------------------------------------------------------------------- colours */

/* The background is made of two pens: each byte has a pixel of each */
constexpr u8 BLACK_PEN = 14;
constexpr u8 BLUE_PEN = 15;
constexpr u8 BACKGROUND = mode0_pixels(BLACK_PEN, BLUE_PEN);

constexpr u8 PENS = 16;

/* Five colours for the bars of five pixels */
#define BAR_PALETTE(a, b, c, d, e) \
    {GA_BLACK, a, b, c, d, e, GA_BLACK, GA_BLACK, GA_BLACK, GA_BLACK, GA_BLACK, GA_BLACK, \
     GA_BLACK, GA_BLACK, GA_BLACK, GA_BLUE}

constexpr u8 bar_palettes[][PENS] = {
    BAR_PALETTE(GA_BRIGHT_WHITE, GA_PASTEL_YELLOW, GA_PINK, GA_PURPLE, GA_MAGENTA),
    BAR_PALETTE(GA_BRIGHT_WHITE, GA_PASTEL_YELLOW, GA_BRIGHT_YELLOW, GA_ORANGE, GA_BRIGHT_RED),
    BAR_PALETTE(GA_BRIGHT_WHITE, GA_PASTEL_CYAN, GA_BRIGHT_CYAN, GA_SKY_BLUE, GA_BRIGHT_BLUE),
    BAR_PALETTE(GA_PASTEL_YELLOW, GA_PASTEL_GREEN, GA_LIME, GA_BRIGHT_GREEN, GA_GREEN),
    BAR_PALETTE(GA_BRIGHT_WHITE, GA_PASTEL_YELLOW, GA_PINK, GA_PURPLE, GA_RED),
    BAR_PALETTE(GA_BRIGHT_WHITE, GA_PASTEL_CYAN, GA_PASTEL_BLUE, GA_MAUVE, GA_MAGENTA),
    BAR_PALETTE(GA_BRIGHT_WHITE, GA_PASTEL_MAGENTA, GA_BRIGHT_MAGENTA, GA_PURPLE, GA_MAGENTA),
    BAR_PALETTE(GA_PASTEL_YELLOW, GA_PASTEL_GREEN, GA_BRIGHT_GREEN, GA_CYAN, GA_GREEN),
};

/* Thirteen colours for the fat bars */
constexpr u8 fat_palettes[][PENS] = {
    {GA_RED, GA_MAGENTA, GA_PURPLE, GA_BRIGHT_MAGENTA, GA_PINK, GA_PASTEL_MAGENTA, GA_PASTEL_GREEN,
     GA_BRIGHT_YELLOW, GA_BRIGHT_WHITE, GA_PASTEL_YELLOW, GA_PASTEL_CYAN, GA_PASTEL_MAGENTA,
     GA_PASTEL_BLUE, GA_MAUVE, GA_BLACK, GA_BLUE},
    {GA_RED, GA_RED, GA_BRIGHT_RED, GA_PURPLE, GA_BRIGHT_MAGENTA, GA_PASTEL_MAGENTA, GA_PASTEL_YELLOW,
     GA_BRIGHT_WHITE, GA_BRIGHT_YELLOW, GA_PASTEL_CYAN, GA_PASTEL_BLUE, GA_SKY_BLUE, GA_BRIGHT_BLUE,
     GA_BLUE, GA_BLACK, GA_BLUE},
};

/* From the darkest to the brightest, for the shade bobs */
constexpr u8 shade_palettes[][PENS] = {
    {GA_BLACK, GA_BLUE, GA_MAGENTA, GA_RED, GA_GREEN, GA_ORANGE, GA_BRIGHT_GREEN, GA_LIME, 0x51,
     GA_PASTEL_GREEN, GA_PASTEL_CYAN, GA_BRIGHT_YELLOW, GA_PASTEL_YELLOW, GA_BRIGHT_WHITE, GA_BLACK,
     GA_BLUE},
    {GA_BLACK, GA_RED, GA_BRIGHT_RED, GA_PURPLE, GA_BRIGHT_MAGENTA, GA_ORANGE, GA_PINK,
     GA_PASTEL_MAGENTA, GA_BRIGHT_CYAN, GA_PASTEL_GREEN, GA_PASTEL_CYAN, GA_BRIGHT_YELLOW,
     GA_PASTEL_YELLOW, GA_BRIGHT_WHITE, GA_BLACK, GA_BLUE},
    {GA_BLACK, GA_BLUE, GA_MAGENTA, GA_RED, GA_BRIGHT_RED, GA_PURPLE, GA_ORANGE, GA_PINK,
     GA_PASTEL_MAGENTA, GA_PASTEL_GREEN, GA_PASTEL_CYAN, GA_BRIGHT_YELLOW, GA_PASTEL_YELLOW,
     GA_BRIGHT_WHITE, GA_BLACK, GA_BLUE},
    {GA_BLACK, GA_BLUE, GA_MAGENTA, GA_MAUVE, GA_PASTEL_BLUE, GA_PASTEL_MAGENTA, 0x41, 0x51,
     GA_BRIGHT_CYAN, GA_PASTEL_GREEN, GA_PASTEL_CYAN, GA_BRIGHT_YELLOW, GA_PASTEL_YELLOW,
     GA_BRIGHT_WHITE, GA_BLACK, GA_BLUE},
};

/* The colours of the letters, on the even and on the odd lines */
constexpr u8 text_colours[][2] = {
    {GA_GREEN, GA_BRIGHT_GREEN},
    {GA_ORANGE, GA_PINK},
    {GA_MAGENTA, GA_BRIGHT_MAGENTA},
    {GA_WHITE, GA_BRIGHT_WHITE},
};

static const u8 *palette = bar_palettes[0];

static void set_palette(void)
{
    const u8 *colour = palette;
    for (u8 pen = 0; pen < PENS; pen++) {
        gate_array(pen);
        gate_array(*colour++);
    }
}

static u8 seed;

/* From 0 to `mask`, which is a power of two less one */
static u8 random(u8 mask)
{
    seed = seed * 5 + 89;
    return seed >> 4 & mask;
}

/* -------------------------------------------------------------------- curves */

/* The numbers with a fraction are multiplied by this one */
constexpr i32 ONE = 4096;
constexpr i32 PI = 12868;

/* The sine of the angle `i`, 256 being a turn, by its series: x - x3/3! + x5/5! - x7/7! + x9/9! */
constexpr i32 sine(u8 i)
{
    bool negative = i >= 128;
    i %= 128;
    if (i > 64) i = 128 - i;
    i32 angle = PI * i / 128;
    i32 square = angle * angle / ONE;
    i32 result = ONE;
    for (i32 n = 8; n > 0; n -= 2) result = ONE - square * result / ONE / (n * (n + 1));
    result = result * angle / ONE;
    return negative ? -result : result;
}

/* The sum of a place of each of the two curves is the place of a bar, in pixels / 2: each has its
   own page, for an index of a byte to be enough */
constexpr u8 CURVE_HEIGHT = 46;
__align(256) const u8 curve[256];
/* The same one where a step of two is taken, and its opposite phase in the odd places: two bars */
__align(256) const u8 double_curve[256];

__compile_time void make_curves(void)
{
    for (u16 i = 0; i < 256; i++) {
        curve[i] = CURVE_HEIGHT * (2 * ONE + sine(i) + sine(2 * i)) / (2 * ONE);
    }
    for (u16 i = 0; i < 256; i += 2) {
        double_curve[i] = curve[i];
        double_curve[i + 1] = curve[(u8)(i + 64)];
    }
}

/* Where the curves start, at each frame */
static u8 first, second;
static const u8 *second_curve;

/* -------------------------------------------------------------- what is visible */

constexpr u8 STEP = 5; /* the rows that appear at each frame, from the bottom */

static u8 rows;      /* where a bar is drawn */
static u8 last_rows; /* the last ones, where something more is done, among `rows` */

/* Lines where nothing changes */
static void wait_lines(u8 lines)
{
    __exact(LINE) do {} while (--lines);
}

/* ---------------------------------------------------------------- simple bars */

/* What the bars have covered: three bytes for each one */
static u8 covered[3 * EFFECT_LINES];

/* Where the last bar is */
static u8 end_i, end_j;
static u8 *end_keep;

/* Remove the bars, the last one first: this is the mirror of what is above */
static void remove_bars(void)
{
    u8 i = end_i, j = end_j;
    const u8 *keep = end_keep;
    u8 bars = rows - last_rows;
    u8 lines = last_rows < bars ? last_rows : bars;
    /* the background is another one there */
    gate_array(BLACK_PEN);
    gate_array(GA_WHITE);
    gate_array(BLUE_PEN);
    gate_array(GA_WHITE);
    if (lines) {
        __exact(LINE) do {
            i--;
            j += 3;
            u8 x = (u8)(curve[i] + curve[j]) / 2 + 2;
            ROW[x] = *--keep;
            x--;
            ROW[x] = *--keep;
            x--;
            ROW[x] = *--keep;
        } while (--lines);
    }
    /* there are fewer bars when they disappear */
    if (last_rows > bars) wait_lines(last_rows - bars);
}

/* A bar of five pixels at each line */
static void draw_bars(void)
{
    u8 i = second, j = first;
    u8 *keep = covered;
    u8 lines = rows - last_rows;
    if (lines) {
        __exact(LINE) do {
            u8 pixel = curve[i] + curve[j];
            u8 x = pixel / 2;
            i++;
            j -= 3;
            if (pixel & 1) {
                u8 old = ROW[x];
                *keep++ = old;
                ROW[x] = old & MODE0_LEFT | mode0_pixels(0, 1);
                x++;
                *keep++ = ROW[x];
                ROW[x] = mode0_pixels(2, 3);
                x++;
                *keep++ = ROW[x];
                ROW[x] = mode0_pixels(4, 5);
            }
            else {
                *keep++ = ROW[x];
                ROW[x] = mode0_pixels(1, 2);
                x++;
                *keep++ = ROW[x];
                ROW[x] = mode0_pixels(3, 4);
                x++;
                u8 old = ROW[x];
                *keep++ = old;
                ROW[x] = old & MODE0_RIGHT | mode0_pixels(5, 0);
            }
        } while (--lines);
    }
    if (last_rows) {
        end_i = i;
        end_j = j;
        end_keep = keep;
        remove_bars();
    }
}

/* The same with 13 pixels */
static void draw_fat_bars(void)
{
    u8 i = second, j = first;
    u8 lines = rows;
    __exact(LINE) do {
        u8 pixel = curve[i] + curve[j];
        u8 x = pixel / 2;
        i++;
        j++;
        if (pixel & 1) {
            ROW[x] = ROW[x] & MODE0_LEFT | mode0_pixels(0, 1);
            x++;
            ROW[x] = mode0_pixels(2, 3);
            x++;
            ROW[x] = mode0_pixels(4, 5);
            x++;
            ROW[x] = mode0_pixels(6, 7);
            x++;
            ROW[x] = mode0_pixels(8, 9);
            x++;
            ROW[x] = mode0_pixels(10, 11);
            x++;
            ROW[x] = mode0_pixels(12, 13);
        }
        else {
            ROW[x] = mode0_pixels(1, 2);
            x++;
            ROW[x] = mode0_pixels(3, 4);
            x++;
            ROW[x] = mode0_pixels(5, 6);
            x++;
            ROW[x] = mode0_pixels(7, 8);
            x++;
            ROW[x] = mode0_pixels(9, 10);
            x++;
            ROW[x] = mode0_pixels(11, 12);
            x++;
            ROW[x] = ROW[x] & MODE0_RIGHT | mode0_pixels(13, 0);
        }
    } while (--lines);
}

/* Two bars at each line. The 64 nops of the line are all used, and this needs the alternate
   registers that the compiler does not have: this is the only effect in assembly, as it is in
   the original. */
void draw_double_bars(void)
{
    u8 i = second, j = first, lines = rows;
    __asm
        ld a,(draw_double_bars.lines)
        ld ixl,a
        ld a,(draw_double_bars.i)
        ld c,a
        ld b,high(double_curve)
        ld a,(draw_double_bars.j)
        ld l,a
        ld h,high(curve)
        exx
        ld h,#c0        ; the row
        ld de,#55aa     ; what is kept at the right, and at the left
        ld bc,#a040     ; the pen 5 at the left, and the pen 1 at the right
        exx
    .line
        repeat 2, bar
            ld a,(bc)
            dec c
            add a,(hl)
            if {bar} == 1
                inc l
            endif
            rra         ; in bytes, and the pixel in the carry
            exx
            ld l,a
            jp c,.right{bar}
            ld (hl),#84 ; pens 1 and 2
            inc l
            ld (hl),#98 ; pens 3 and 4
            inc l
            ld a,(hl)
            and d
            or b
            ld (hl),a
            jr .done{bar}
    .right{bar}
            ld a,(hl)
            and e
            or c
            ld (hl),a
            inc l
            ld (hl),#4c ; pens 2 and 3
            inc l
            ld (hl),#70 ; pens 4 and 5
            defs 3
    .done{bar}
            exx
        endrepeat
        dec ixl
        jp nz,.line
    __endasm;
}

/* The bars have two pairs of pens, that change every 16 lines. In each pair, the pen 4 has
   another colour on the odd lines. */
constexpr u8 BAND = 16;
__align(256) static const u8 bands[256];
__align(256) static u8 band_colours[256];
static u8 band_start;

__compile_time void make_bands(void)
{
    for (u16 i = 0; i < 256; i++) bands[i] = i & BAND ? mode0_pixels(4, 5) : mode0_pixels(1, 2);
}

static void prepare_bands(void)
{
    band_colours[0] = palette[5];
    band_colours[1] = palette[4];
    /* this repeats them, as `ldir` copies the bytes one after the other */
    memcpy(band_colours + 2, band_colours, sizeof band_colours - 2);
}

static void draw_bands(void)
{
    u8 i = second, j = first, band = band_start--;
    u8 lines = rows;
    gate_array(4);
    __exact(LINE) do {
        gate_array(band_colours[band]);
        u8 pixels = bands[band];
        band++;
        u8 pixel = curve[i] + curve[j];
        i--;
        j--;
        u8 x = pixel / 2;
        if (pixel & 1) {
            ROW[x] = (ROW[x] ^ pixels) & MODE0_LEFT ^ pixels;
            x++;
            ROW[x] = pixels;
            x++;
            ROW[x] = pixels;
        }
        else {
            ROW[x] = pixels;
            x++;
            ROW[x] = pixels;
            x++;
            ROW[x] = (ROW[x] ^ pixels) & MODE0_RIGHT ^ pixels;
        }
    } while (--lines);
}

/* Shade bobs: each pixel that is drawn receives the next pen. These give what a byte becomes when
   its two pixels change, or only one. */
constexpr u8 BRIGHTEST = 13;
__align(256) static const u8 brighter[256];
__align(256) static const u8 brighter_left[256];
__align(256) static const u8 brighter_right[256];

constexpr u8 next_shade(u8 pen)
{
    return pen == BRIGHTEST ? pen : pen > BRIGHTEST ? 0 : pen + 1;
}

__compile_time void make_shades(void)
{
    for (u8 left = 0; left < PENS; left++) {
        for (u8 right = 0; right < PENS; right++) {
            u8 byte = mode0_pixels(left, right);
            brighter[byte] = mode0_pixels(next_shade(left), next_shade(right));
            brighter_left[byte] = mode0_pixels(next_shade(left), right);
            brighter_right[byte] = mode0_pixels(left, next_shade(right));
        }
    }
}

static void draw_shade_bobs(void)
{
    u8 i = second, j = first;
    u8 lines = rows;
    __exact(LINE) do {
        u8 pixel = double_curve[i] + curve[j];
        u8 x = pixel / 2;
        i++;
        j += 3;
        if (pixel & 1) {
            ROW[x] = brighter_right[ROW[x]];
            x++;
            ROW[x] = brighter[ROW[x]];
            x++;
            ROW[x] = brighter[ROW[x]];
        }
        else {
            ROW[x] = brighter[ROW[x]];
            x++;
            ROW[x] = brighter[ROW[x]];
            x++;
            ROW[x] = brighter_left[ROW[x]];
        }
    } while (--lines);
}

/* ------------------------------------------------------------- reversed bars */

/* The last bar is at the top, and covers the other ones. There are two lines for each bar: all of
   them are drawn in the line that is not displayed, and at the next frame they are removed from
   it, the last one first, while it is displayed. */
constexpr u8 REVERSED_ROWS = EFFECT_LINES / 2;
constexpr u16 REVERSED_SIZE = 4 * REVERSED_ROWS; /* for each bar: its place, and what it covers */
static u8 covered_now[2][REVERSED_SIZE];
static bool other_is_shown;
/* This effect has its own places in the curves, and they go on when it comes back */
static u8 reversed_first, reversed_second;

#define DRAW_REVERSED \
    if (pixel & 1) { \
        u8 old = to[x]; \
        *keep++ = old; \
        to[x] = old & MODE0_LEFT | mode0_pixels(0, 1); \
        x++; \
        *keep++ = to[x]; \
        to[x] = mode0_pixels(2, 3); \
        x++; \
        *keep++ = to[x]; \
        to[x] = mode0_pixels(4, 5); \
    } \
    else { \
        *keep++ = to[x]; \
        to[x] = mode0_pixels(1, 2); \
        x++; \
        *keep++ = to[x]; \
        to[x] = mode0_pixels(3, 4); \
        x++; \
        u8 old = to[x]; \
        *keep++ = old; \
        to[x] = old & MODE0_RIGHT | mode0_pixels(5, 0); \
    } \
    *keep++ = x;

static inline void draw_reversed(u8 *to, u8 *shown, u8 *keep, const u8 *removed)
{
    u8 i = reversed_first, j = reversed_second;
    u8 lines = rows - last_rows;
    if (lines) {
        __exact(2 * LINE) do {
            u8 pixel = curve[i] + curve[j];
            u8 x = pixel / 2;
            i += 3;
            j++;
            DRAW_REVERSED
        } while (--lines);
    }
    lines = last_rows;
    if (lines) {
        __exact(2 * LINE) do {
            u8 x = *--removed;
            shown[x] = *--removed;
            x--;
            shown[x] = *--removed;
            x--;
            shown[x] = *--removed;
            u8 pixel = curve[i] + curve[j];
            x = pixel / 2;
            i += 3;
            j++;
            DRAW_REVERSED
        } while (--lines);
    }
}
static void draw_in_row(void)
{
    draw_reversed(ROW, OTHER_ROW, covered_now[0], covered_now[1] + REVERSED_SIZE);
}

static void draw_in_other_row(void)
{
    draw_reversed(OTHER_ROW, ROW, covered_now[1], covered_now[0] + REVERSED_SIZE);
}

static void draw_reversed_bars(void)
{
    if (other_is_shown) draw_in_row();
    else draw_in_other_row();
}

/* ---------------------------------------------------------------- big letters */

/* They are made of colours that change during the lines: the Gate Array receives a byte every 4
   nops, the one of the background or the one of the letter. The instructions that send them are
   modified to move the text, so this is a program in a table. */
constexpr u8 COLUMNS = 13;
constexpr u8 LETTER_ROWS = 8;
constexpr u8 DOT_HEIGHT = 24; /* lines */

/* `out (c),r` is two bytes, and the second one says what r is */
constexpr u8 OUT = 0xED;
constexpr u8 SEND_C = 0x49;
constexpr u8 SEND_D = 0x51;
constexpr u8 SEND_E = 0x59;

/* A row of dots: 12 times two lines, of 64 nops each */
typedef struct {
    u8 set_count[2]; /* ld l,12 */
    u8 wait[6];
    u8 even[COLUMNS][2];
    u8 wait_next_line[12];
    u8 odd[COLUMNS][2];
    u8 loop[5]; /* dec l : jr z,$+4 : jr wait */
} DotRow;

static struct {
    u8 half_column[2]; /* to start a little later */
    DotRow rows[LETTER_ROWS];
    u8 end; /* ret */
} big_text;

typedef void ShowText(u16 colours __reg(de), u16 background __reg(bc));

__compile_time void make_big_text(void)
{
    for (u8 y = 0; y < LETTER_ROWS; y++) {
        DotRow *row = &big_text.rows[y];
        row->set_count[0] = 0x2E;
        row->set_count[1] = DOT_HEIGHT / 2;
        for (u8 x = 0; x < COLUMNS; x++) {
            row->even[x][0] = row->odd[x][0] = OUT;
            row->even[x][1] = row->odd[x][1] = SEND_C;
        }
        row->loop[0] = 0x2D;
        row->loop[1] = 0x28;
        row->loop[2] = 2;
        row->loop[3] = 0x18;
        row->loop[4] = sizeof row->set_count - sizeof(DotRow);
    }
    big_text.end = 0xC9;
}

/* The letters of the ROM */
#define ROM_LETTERS ((const u8 *)0x3900)
constexpr u8 FIRST_LETTER = ' ';
static u8 letters[(256 - FIRST_LETTER) * LETTER_ROWS];

static const u8 *text;
static u8 letter[LETTER_ROWS]; /* what has not been displayed of the last one */
static u8 letter_column;
static bool is_half;           /* half a column at each frame */

static const u8 *letter_of(u8 c)
{
    return letters + (c - FIRST_LETTER) * LETTER_ROWS;
}

/* Prepare the next column of the text. Gives false at its end, when only the first column of the
   last letter, a space, has been used: a text starts with the seven others. */
static bool next_column(void)
{
    if (letter_column == 1 && !*text) return false;
    if (!letter_column) memcpy(letter, letter_of(*text++), LETTER_ROWS);
    letter_column = (letter_column + 1) % 8;
    return true;
}

/* Move half of the rows by one column */
static inline void scroll_rows(u8 y)
{
    DotRow *row = &big_text.rows[y];
    u8 *dots = letter + y;
    for (u8 n = LETTER_ROWS / 2; n > 0; n--) {
        fast_copy(row->even, row->even + 1, sizeof row->even - 2);
        fast_copy(row->odd, row->odd + 1, sizeof row->odd - 2);
        u8 even = SEND_C, odd = SEND_C;
        if (*dots & 0x80) {
            even = SEND_E;
            odd = SEND_D;
        }
        *dots <<= 1;
        row->even[COLUMNS - 1][1] = even;
        row->odd[COLUMNS - 1][1] = odd;
        dots++;
        row++;
    }
}

static const u8 *colours;

/* The position of the text in the line, in nops */
constexpr u8 TEXT_LEFT = 31;

/* The text moves while there is nothing to display: its bottom is done above it, and its top below
   it, for the next frame */
static void draw_text(void)
{
    __exact(26 * LINE) {
        if (!is_half) scroll_rows(LETTER_ROWS / 2);
    }
    ShowText *show;
    __exact(LINE + TEXT_LEFT) {
        gate_array(BLACK_PEN);
        show = (ShowText *)(is_half ? big_text.rows[0].set_count : big_text.half_column);
    }
    show(colours[1] << 8 | colours[0], 0x7F00 | GA_BLACK);
    __exact(38 * LINE - 2 * TEXT_LEFT) {
        if (is_half) scroll_rows(0);
    }
}

/* --------------------------------------------------------------------- music */

/* The music is a file of Arkos Tracker, made for this address */
#define MUSIC ((u8 *)0x4000)
static const u8 music[] = {
#embed "assets/music.bin"
};

#include_asm "assets/player.asm"
extern void PLY_Init(const u8 *music __reg(de));
/* Compute the next frame, then send it, always in the same time */
extern void PLY_Play(void);
extern void PLY_SendRegisters_Real(void);
extern const u8 *volatile PLY_Position;

static bool music_ends(void)
{
    return *PLY_Position & 1;
}

/* --------------------------------------------------------------------- scenes */

constexpr u16 SCENE_FRAMES = 6 * 50;

/* Where something more is done, this starts with one row, up to half of the lines and this one */
constexpr u8 FIRST_ROWS = 1;
constexpr u8 MORE_ROWS = EFFECT_LINES / 2 + FIRST_ROWS;
static u8 wanted_rows;

typedef struct {
    const u8 *text;
    void (*draw)(void);
    /* the steps of the two curves at each frame */
    i8 first_step, second_step;
    u8 rows;
    /* once all the rows are there, how many of the last ones do something more */
    u8 wanted_rows;
    /* its own palettes, otherwise it has one of those of the bars */
    const u8 (*palettes)[PENS];
    u8 last_palette;
} Scene;

static const Scene scenes[] = {
    {" \xFA Wunderbar \xFB   ", draw_bars, -1, -2, EFFECT_LINES, 0},
    {"Enlarge them   ", draw_fat_bars, -1, 3, EFFECT_LINES, 0, fat_palettes, 1},
    {"Double them   ", draw_double_bars, 2, 1, EFFECT_LINES, 0},
    {"Symmetry   ", draw_bars, -1, -2, EFFECT_LINES, MORE_ROWS},
    {"Mirror mirror   ", draw_reversed_bars, -1, 3, REVERSED_ROWS, MORE_ROWS},
    {"Remove colors   ", draw_bands, 2, 1, EFFECT_LINES, 0},
    {"\xE4Overlanders\xE4   ", draw_shade_bobs, 1, -1, EFFECT_LINES, 0, shade_palettes, 3},
};

static const Scene *scene;

static enum { TEXT, APPEAR, COMPLETE, SHOW, SIMPLIFY, DISAPPEAR, WAIT_MUSIC } stage;
static u16 remaining; /* frames */

static void start_text(void)
{
    stage = TEXT;
    text = scene->text;
    letter_column = 1;
    is_half = false;
    colours = text_colours[random(3)];
}

static void start_effect(void)
{
    stage = APPEAR;
    second = 0;
    wanted_rows = 0;
    palette = scene->palettes ? scene->palettes[random(scene->last_palette)]
                              : bar_palettes[random(7)];
    if (scene->draw == draw_bands) prepare_bands();
}

/* What changes at each frame */
static void next_frame(void)
{
    switch (stage) {
        case TEXT:
            is_half = !is_half;
            if (is_half && !next_column()) start_effect();
            break;
        case APPEAR:
            rows += STEP;
            if (rows != scene->rows) break;
            stage = SHOW;
            if (scene->wanted_rows) {
                stage = COMPLETE;
                wanted_rows = FIRST_ROWS;
            }
            remaining = SCENE_FRAMES;
            break;
        case COMPLETE:
            if (wanted_rows == scene->wanted_rows) stage = SHOW;
            else wanted_rows += STEP;
            break;
        case SHOW:
            if (!--remaining) stage = scene->draw == draw_reversed_bars ? SIMPLIFY : DISAPPEAR;
            break;
        case SIMPLIFY:
            if (wanted_rows > STEP) {
                wanted_rows -= STEP;
                break;
            }
            wanted_rows = 0;
            stage = DISAPPEAR;
            break;
        case DISAPPEAR:
            rows -= STEP;
            if (rows) break;
            /* the last move of the curves, as the next effect goes on from there */
            first += scene->first_step;
            if (++scene == scenes + sizeof scenes / sizeof *scenes) {
                scene = scenes;
                stage = WAIT_MUSIC;
            }
            else {
                start_text();
            }
            break;
        case WAIT_MUSIC:
            if (music_ends()) start_text();
            break;
    }
}

static void clear_row(u8 *row)
{
    memset(row, BACKGROUND, ROW_WIDTH);
}

/* Before the lines of the effect, all that can be done is done */
static u8 lines_above;
static void (*effect)(void);

static void prepare_rows(void)
{
    if (!rows) return;
    effect = scene->draw;
    last_rows = wanted_rows < rows ? wanted_rows : rows;
    lines_above = EFFECT_LINES - (scene->rows == REVERSED_ROWS ? 2 * rows : rows);
    if (effect == draw_reversed_bars) {
        reversed_first += scene->first_step;
        reversed_second += scene->second_step;
        other_is_shown = !other_is_shown;
        display(other_is_shown ? OTHER_ROW : ROW);
        clear_row(other_is_shown ? ROW : OTHER_ROW);
    }
    else {
        first += scene->first_step;
        second += scene->second_step;
        clear_row(ROW);
        display(ROW);
    }
}

/* With these nops, a frame has 312 lines. What the effects do out of their exact loops lasts from
   1 to 2 lines. The few nops of difference between them do not matter, as the next frame starts
   again from an interrupt: this is the middle of what is possible. */
constexpr u16 BELOW = 6 * LINE + 30;

static void draw(void)
{
    if (rows) {
        if (lines_above) wait_lines(lines_above);
        effect();
        /* removing the bars takes longer */
        if (effect == draw_bars && last_rows) __wait(BELOW - 100);
        else __wait(BELOW);
    }
    else if (stage == TEXT) {
        draw_text();
    }
    else {
        wait_lines(EFFECT_LINES);
        __wait(BELOW + LINE);
    }
}

/* ----------------------------------------------------------------- the start */

/* The noise of the original: registers of the sound chip */
static const u8 noise[] = {0x7D, 2, 0x7E, 2, 0x7F, 2, 0, 0x38, 16, 16, 16, 0x50, 0xC3, 13};

constexpr u8 INTRO_WIDTH = 5;
static const u8 intro[] =
    "AKS  "
    " and "
    "  BND"
    " are "
    "BACK!"
    "     "
    "     "
    "     ";
constexpr u8 INTRO_LETTERS = sizeof intro - 1;

/* Each dot of the letters is a little maze of two diagonals */
static void show_intro(void)
{
    SCR_SET_MODE(2);
    TXT_SET_CURSOR(1, 28);
    for (const u8 *line = intro; line < intro + INTRO_LETTERS; line += INTRO_WIDTH) {
        for (u8 y = 0; y < 8; y++) {
            for (u8 i = 0; i < INTRO_WIDTH; i++) {
                u8 dots = letter_of(line[i])[y];
                for (u8 x = 0; x < 8; x++) {
                    for (u8 half = 0; half < 2; half++) {
                        if (dots & 0x80) TXT_WR_CHAR(0xC8 + random(1));
                        else TXT_OUTPUT(' ');
                    }
                    dots <<= 1;
                }
            }
        }
    }
}

static void start_with_firmware(void)
{
    for (u8 i = 0; i < sizeof noise; i++) MC_SOUND_REGISTER(i, noise[i]);
    SCR_SET_FLASHING(1, 1);
    SCR_SET_INK(0, 1, 1);
    SCR_SET_BORDER(1, 1);
    SCR_SET_INK(1, 19, 18);
    /* a line less, not to see it when it is drawn */
    write_crtc(6, 24);
    seed = KL_TIME_PLEASE();
    KL_L_ROM_ENABLE();
    memcpy(letters, ROM_LETTERS, sizeof letters);
    KL_L_ROM_DISABLE();
    KL_U_ROM_DISABLE();
    u8 wait = 0;
    do wait_vsync(); while (--wait);
    show_intro();
    write_crtc(CRTC_WIDTH, 0);
}

/* ---------------------------------------------------------------------- main */

static void prepare_machine(void) __bare
{
    clear_row(ROW);
    clear_row(OTHER_ROW);
    clear_row(BLANK_ROW);
    memcpy(MUSIC, music, sizeof music);
    PLY_Init(MUSIC);
    set_mode(0);
    write_crtc(CRTC_WIDTH, ROW_WIDTH / 2);
    write_crtc(CRTC_RIGHT, 50);
    write_crtc(6, 127);
    /* The next vertical synchronisation will be with the first row, and still 312 lines after
       this one, which is with the row 30 */
    wait_vsync();
    write_crtc(CRTC_ROWS, 30 + 39 - 1);
    write_crtc(CRTC_SYNC, 0);
    wait_vsync();
}

void main(void)
{
    start_with_firmware();
    __bare_metal {
        disable_interrupts();
        prepare_machine();
        scene = scenes;
        start_text();
        for (;;) {
            /* The vertical synchronisation has just begun. From there, the screen has a single
               line that is displayed 312 times. */
            write_crtc(CRTC_ROW_LINES, 0);
            write_crtc(CRTC_ROWS, 0);
            write_crtc(CRTC_SYNC, 127);
            PLY_SendRegisters_Real();
            display(BLANK_ROW);
            set_palette();
            /* The first interrupt is already there. To take it now, and not 32 lines after the
               synchronisation, leaves the next one where it is. */
            enable_interrupts();
            /* before the first line that can be seen */
            next_frame();
            prepare_rows();
            PLY_Play();
            /* the second interrupt of the frame: what follows always starts there */
            wait_interrupt();
            disable_interrupts();
            draw();
            write_crtc(CRTC_SYNC, 0);
        }
    }
}

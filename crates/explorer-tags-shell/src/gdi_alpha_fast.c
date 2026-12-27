#include <stddef.h>
#include <stdint.h>
#include <emmintrin.h>

/*
 * Vectorized SSE2 extraction of premultiplied BGRA from black/white dual-pass
 * GDI text surfaces. Matches the scalar reference formula bit-for-bit:
 *   a_c   = clamp(255 - (white_c - black_c), 0, 255)   for c in {B, G, R}
 *   alpha = clamp((a_B + a_G + a_R + 1) / 3, 0, 255)
 *   out_c = min(black_c, alpha), out_A = alpha
 */
void et_extract_dual_pass_bgra_sse2(
    uint8_t *black_bgra,
    const uint8_t *white_bgra,
    size_t byte_len
) {
    const size_t pixel_bytes = byte_len & ~(size_t)3;
    size_t i = 0;

    const __m128i ff = _mm_set1_epi8((char)0xFF);
    const __m128i zero = _mm_setzero_si128();
    const __m128i one_16 = _mm_set1_epi16(1);
    const __m128i mul_div3 = _mm_set1_epi16((short)0xAAAB);
    const __m128i max_255 = _mm_set1_epi16(255);
    const __m128i alpha_mask = _mm_set1_epi32((int)0xFF000000u);

    /* Process 4 BGRA pixels (16 bytes) per iteration */
    for (; i + 16 <= pixel_bytes; i += 16) {
        __m128i b_px = _mm_loadu_si128((const __m128i *)(black_bgra + i));
        __m128i w_px = _mm_loadu_si128((const __m128i *)(white_bgra + i));

        /* clamp(255 - (w - b), 0, 255) == 255 ^ subs_epu8(w, b) */
        __m128i a_byte = _mm_xor_si128(_mm_subs_epu8(w_px, b_px), ff);

        /* Unpack to 16-bit lanes for 2 pixels low + 2 pixels high: [B, G, R, A, B, G, R, A] */
        __m128i a_lo = _mm_unpacklo_epi8(a_byte, zero);
        __m128i a_hi = _mm_unpackhi_epi8(a_byte, zero);

        /* Shift to gather B, G, R in lane 0 and lane 4 of each 128-bit half */
        __m128i b_lo = a_lo;
        __m128i g_lo = _mm_srli_epi64(a_lo, 16);
        __m128i r_lo = _mm_srli_epi64(a_lo, 32);
        __m128i sum_lo = _mm_add_epi16(_mm_add_epi16(b_lo, g_lo), _mm_add_epi16(r_lo, one_16));

        __m128i b_hi = a_hi;
        __m128i g_hi = _mm_srli_epi64(a_hi, 16);
        __m128i r_hi = _mm_srli_epi64(a_hi, 32);
        __m128i sum_hi = _mm_add_epi16(_mm_add_epi16(b_hi, g_hi), _mm_add_epi16(r_hi, one_16));

        /* Exact division by 3 for 0..=766: (sum * 0xAAAB) >> 17 */
        __m128i al_lo = _mm_srli_epi16(_mm_mulhi_epu16(sum_lo, mul_div3), 1);
        __m128i al_hi = _mm_srli_epi16(_mm_mulhi_epu16(sum_hi, mul_div3), 1);
        al_lo = _mm_min_epi16(al_lo, max_255);
        al_hi = _mm_min_epi16(al_hi, max_255);

        /* Broadcast pixel alpha from lane 0 -> lanes 0..3 and lane 4 -> lanes 4..7 */
        al_lo = _mm_shufflelo_epi16(al_lo, _MM_SHUFFLE(0, 0, 0, 0));
        al_lo = _mm_shufflehi_epi16(al_lo, _MM_SHUFFLE(0, 0, 0, 0));
        al_hi = _mm_shufflelo_epi16(al_hi, _MM_SHUFFLE(0, 0, 0, 0));
        al_hi = _mm_shufflehi_epi16(al_hi, _MM_SHUFFLE(0, 0, 0, 0));

        __m128i al_packed = _mm_packus_epi16(al_lo, al_hi);
        /* clamp(black_c, 0, alpha) for B/G/R, and set A = alpha */
        __m128i clamped = _mm_min_epu8(b_px, al_packed);
        __m128i out = _mm_or_si128(
            _mm_andnot_si128(alpha_mask, clamped),
            _mm_and_si128(alpha_mask, al_packed)
        );
        _mm_storeu_si128((__m128i *)(black_bgra + i), out);
    }

    /* Scalar tail for remaining 0..3 pixels */
    for (; i + 4 <= pixel_bytes; i += 4) {
        int bb = black_bgra[i];
        int bg = black_bgra[i + 1];
        int br = black_bgra[i + 2];

        int wb = white_bgra[i];
        int wg = white_bgra[i + 1];
        int wr = white_bgra[i + 2];

        int ab = 255 - (wb - bb);
        int ag = 255 - (wg - bg);
        int ar = 255 - (wr - br);
        if (ab < 0) ab = 0; else if (ab > 255) ab = 255;
        if (ag < 0) ag = 0; else if (ag > 255) ag = 255;
        if (ar < 0) ar = 0; else if (ar > 255) ar = 255;

        int alpha = (ab + ag + ar + 1) / 3;
        if (alpha < 0) alpha = 0; else if (alpha > 255) alpha = 255;

        if (alpha == 0) {
            black_bgra[i] = 0;
            black_bgra[i + 1] = 0;
            black_bgra[i + 2] = 0;
            black_bgra[i + 3] = 0;
        } else {
            black_bgra[i] = (uint8_t)(bb < alpha ? bb : alpha);
            black_bgra[i + 1] = (uint8_t)(bg < alpha ? bg : alpha);
            black_bgra[i + 2] = (uint8_t)(br < alpha ? br : alpha);
            black_bgra[i + 3] = (uint8_t)alpha;
        }
    }
}

/* Fast 32-bit BGRA rectangular fill for DIB scratch surfaces. */
void et_fill_u32_rect(uint32_t *dst, size_t stride_px, int w, int h, uint32_t bgra) {
    if (!dst || w <= 0 || h <= 0) {
        return;
    }
    for (int y = 0; y < h; y++) {
        uint32_t *row = dst + (size_t)y * stride_px;
        for (int x = 0; x < w; x++) {
            row[x] = bgra;
        }
    }
}

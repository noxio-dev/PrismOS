/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * Minimal iconv for PrismOS: UTF-8, ASCII, ISO-8859-1, and what xorriso
 * (usr/ports/imgtools) writes Joliet names with: UTF-16BE, UCS-2BE, wchar_t.
 */
#include <errno.h>
#include <iconv.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

enum enc { ENC_BAD = 0, ENC_UTF8, ENC_ASCII, ENC_LATIN1, ENC_UTF16BE, ENC_UCS2BE, ENC_WCHAR };

struct iconv_cd {
	int from;
	int to;
};

static void normalize(const char *name, char *out, size_t outsz)
{
	size_t i, j = 0;

	if (!name)
		name = "";
	/* drop a //TRANSLIT / //IGNORE suffix */
	for (i = 0; name[i] && name[i] != '/'; i++) {
		unsigned char c = (unsigned char)name[i];
		if (c == '-' || c == '_' || c == ' ' || c == '.')
			continue;
		if (j + 1 < outsz) {
			if (c >= 'a' && c <= 'z')
				c = (unsigned char)(c - 'a' + 'A');
			out[j++] = (char)c;
		}
	}
	out[j] = '\0';
}

static int lookup(const char *name)
{
	char n[32];

	normalize(name, n, sizeof(n));
	if (strcmp(n, "UTF8") == 0 || strcmp(n, "UNICODE") == 0 ||
	    strcmp(n, "UNICODE11UTF8") == 0)
		return ENC_UTF8;
	if (strcmp(n, "ASCII") == 0 || strcmp(n, "USASCII") == 0 ||
	    strcmp(n, "ANSIX3.41968") == 0 || strcmp(n, "ANSIX341968") == 0 ||
	    strcmp(n, "ISO646US") == 0 || strcmp(n, "ISOIR6") == 0 ||
	    strcmp(n, "ANSIX3.4") == 0)
		return ENC_ASCII;
	if (strcmp(n, "ISO88591") == 0 || strcmp(n, "ISOIR100") == 0 ||
	    strcmp(n, "LATIN1") == 0 || strcmp(n, "L1") == 0 ||
	    strcmp(n, "CP819") == 0 || strcmp(n, "IBM819") == 0 ||
	    strcmp(n, "CSISOLATIN1") == 0)
		return ENC_LATIN1;
	if (strcmp(n, "UTF16BE") == 0)
		return ENC_UTF16BE;
	if (strcmp(n, "UCS2BE") == 0)
		return ENC_UCS2BE;
	if (strcmp(n, "WCHART") == 0)
		return ENC_WCHAR;
	return ENC_BAD;
}

iconv_t iconv_open(const char *tocode, const char *fromcode)
{
	struct iconv_cd *cd;
	int from = lookup(fromcode);
	int to = lookup(tocode);

	if (from == ENC_BAD || to == ENC_BAD) {
		errno = EINVAL;
		return (iconv_t)-1;
	}
	cd = malloc(sizeof(*cd));
	if (!cd) {
		errno = ENOMEM;
		return (iconv_t)-1;
	}
	cd->from = from;
	cd->to = to;
	return (iconv_t)cd;
}

/* decode one codepoint; returns bytes consumed or 0 on error (errno set) */
static size_t decode_one(int enc, const unsigned char *in, size_t inleft,
                         uint32_t *cp)
{
	unsigned char c;

	if (inleft == 0)
		return 0;
	c = in[0];
	switch (enc) {
	case ENC_ASCII:
		if (c >= 0x80) {
			errno = EILSEQ;
			return 0;
		}
		*cp = c;
		return 1;
	case ENC_LATIN1:
		*cp = c;
		return 1;
	case ENC_UTF8: {
		size_t n;
		uint32_t v;

		if (c < 0x80) {
			*cp = c;
			return 1;
		} else if ((c & 0xE0) == 0xC0) {
			n = 2;
			v = c & 0x1F;
		} else if ((c & 0xF0) == 0xE0) {
			n = 3;
			v = c & 0x0F;
		} else if ((c & 0xF8) == 0xF0) {
			n = 4;
			v = c & 0x07;
		} else {
			errno = EILSEQ;
			return 0;
		}
		if (inleft < n) {
			errno = EINVAL;
			return 0;
		}
		for (size_t k = 1; k < n; k++) {
			if ((in[k] & 0xC0) != 0x80) {
				errno = EILSEQ;
				return 0;
			}
			v = (v << 6) | (in[k] & 0x3F);
		}
		if ((n == 2 && v < 0x80) || (n == 3 && v < 0x800) ||
		    (n == 4 && v < 0x10000) || v > 0x10FFFF ||
		    (v >= 0xD800 && v <= 0xDFFF)) {
			errno = EILSEQ;
			return 0;
		}
		*cp = v;
		return n;
	}
	case ENC_UTF16BE:
	case ENC_UCS2BE: {
		uint32_t lo;

		if (inleft < 2) {
			errno = EINVAL;
			return 0;
		}
		*cp = (uint32_t)in[0] << 8 | in[1];
		if (*cp < 0xD800 || *cp > 0xDFFF)
			return 2;
		if (enc == ENC_UCS2BE || *cp > 0xDBFF) {
			errno = EILSEQ;
			return 0;
		}
		if (inleft < 4) {
			errno = EINVAL;
			return 0;
		}
		lo = (uint32_t)in[2] << 8 | in[3];
		if (lo < 0xDC00 || lo > 0xDFFF) {
			errno = EILSEQ;
			return 0;
		}
		*cp = 0x10000 + ((*cp - 0xD800) << 10) + (lo - 0xDC00);
		return 4;
	}
	case ENC_WCHAR: {
		wchar_t w;

		if (inleft < sizeof(w)) {
			errno = EINVAL;
			return 0;
		}
		memcpy(&w, in, sizeof(w));
		*cp = (uint32_t)w;
		if (*cp > 0x10FFFF || (*cp >= 0xD800 && *cp <= 0xDFFF)) {
			errno = EILSEQ;
			return 0;
		}
		return sizeof(w);
	}
	default:
		errno = EINVAL;
		return 0;
	}
}

/* encode one codepoint; returns bytes written or 0 on error (errno set) */
static size_t encode_one(int enc, uint32_t cp, unsigned char *out, size_t outleft)
{
	switch (enc) {
	case ENC_ASCII:
		if (cp >= 0x80) {
			errno = EILSEQ;
			return 0;
		}
		if (outleft < 1) {
			errno = E2BIG;
			return 0;
		}
		out[0] = (unsigned char)cp;
		return 1;
	case ENC_LATIN1:
		if (cp > 0xFF) {
			errno = EILSEQ;
			return 0;
		}
		if (outleft < 1) {
			errno = E2BIG;
			return 0;
		}
		out[0] = (unsigned char)cp;
		return 1;
	case ENC_UTF8: {
		size_t n;

		if (cp < 0x80)
			n = 1;
		else if (cp < 0x800)
			n = 2;
		else if (cp < 0x10000)
			n = 3;
		else if (cp <= 0x10FFFF)
			n = 4;
		else {
			errno = EILSEQ;
			return 0;
		}
		if (outleft < n) {
			errno = E2BIG;
			return 0;
		}
		if (n == 1) {
			out[0] = (unsigned char)cp;
		} else if (n == 2) {
			out[0] = (unsigned char)(0xC0 | (cp >> 6));
			out[1] = (unsigned char)(0x80 | (cp & 0x3F));
		} else if (n == 3) {
			out[0] = (unsigned char)(0xE0 | (cp >> 12));
			out[1] = (unsigned char)(0x80 | ((cp >> 6) & 0x3F));
			out[2] = (unsigned char)(0x80 | (cp & 0x3F));
		} else {
			out[0] = (unsigned char)(0xF0 | (cp >> 18));
			out[1] = (unsigned char)(0x80 | ((cp >> 12) & 0x3F));
			out[2] = (unsigned char)(0x80 | ((cp >> 6) & 0x3F));
			out[3] = (unsigned char)(0x80 | (cp & 0x3F));
		}
		return n;
	}
	case ENC_UTF16BE:
	case ENC_UCS2BE: {
		size_t n = cp < 0x10000 ? 2 : 4;
		uint32_t hi = cp, lo;

		if (n == 4 && enc == ENC_UCS2BE) {
			errno = EILSEQ;
			return 0;
		}
		if (outleft < n) {
			errno = E2BIG;
			return 0;
		}
		if (n == 4) {
			hi = 0xD800 + ((cp - 0x10000) >> 10);
			lo = 0xDC00 + (cp & 0x3FF);
			out[2] = (unsigned char)(lo >> 8);
			out[3] = (unsigned char)lo;
		}
		out[0] = (unsigned char)(hi >> 8);
		out[1] = (unsigned char)hi;
		return n;
	}
	case ENC_WCHAR: {
		wchar_t w = (wchar_t)cp;

		if (outleft < sizeof(w)) {
			errno = E2BIG;
			return 0;
		}
		memcpy(out, &w, sizeof(w));
		return sizeof(w);
	}
	default:
		errno = EINVAL;
		return 0;
	}
}

size_t iconv(iconv_t cdv, char **inbuf, size_t *inbytesleft,
             char **outbuf, size_t *outbytesleft)
{
	struct iconv_cd *cd = (struct iconv_cd *)cdv;

	if (!cd) {
		errno = EBADF;
		return (size_t)-1;
	}
	if (!inbuf || !*inbuf) {
		/* reset / flush: stateless encodings have nothing to do */
		if (outbuf && *outbuf && outbytesleft && *outbytesleft > 0) {
			/* no shift state */
			return 0;
		}
		return 0;
	}
	if (!outbuf || !*outbuf || !inbytesleft || !outbytesleft)
		return (size_t)-1;

	while (*inbytesleft > 0) {
		uint32_t cp = 0;
		size_t consumed;
		size_t produced;
		unsigned char tmp[4];

		consumed = decode_one(cd->from, (const unsigned char *)*inbuf,
		                      *inbytesleft, &cp);
		if (consumed == 0)
			return (size_t)-1;
		/* encode first into a scratch buffer so E2BIG does not
		 * half-consume a character */
		produced = encode_one(cd->to, cp, tmp, sizeof(tmp));
		if (produced == 0)
			return (size_t)-1;
		if (*outbytesleft < produced) {
			errno = E2BIG;
			return (size_t)-1;
		}
		memcpy(*outbuf, tmp, produced);
		*inbuf += consumed;
		*inbytesleft -= consumed;
		*outbuf += produced;
		*outbytesleft -= produced;
	}
	return 0;
}

int iconv_close(iconv_t cdv)
{
	struct iconv_cd *cd = (struct iconv_cd *)cdv;

	if (!cd) {
		errno = EBADF;
		return -1;
	}
	free(cd);
	return 0;
}

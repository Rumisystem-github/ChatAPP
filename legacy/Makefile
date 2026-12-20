CC ?= cc
CFLAGS ?= -O2
GTK_CFLAGS := $(shell pkg-config --cflags gtk+-2.0)
GTK_LIBS := $(shell pkg-config --libs gtk+-2.0)

rumichat-legacy: main.c
	$(CC) $(CFLAGS) $(GTK_CFLAGS) -o $@ main.c $(GTK_LIBS)

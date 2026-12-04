# Build the project
CC := gcc
CFLAGS ?= -O2 -Wall
OBJS = main.o util.o

.PHONY: all clean

all: app

app: $(OBJS)
	$(CC) $(CFLAGS) -o $@ $^

%.o: %.c
	@echo "compiling $<"
	$(CC) -c $< -o $@

ifeq ($(OS),Windows_NT)
EXT = .exe
endif

clean:
	rm -f $(OBJS) app

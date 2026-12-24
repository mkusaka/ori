/*
 * Lists the loose references of refs/heads, as reading them inside the loop
 * over the directory does it; with FIRST or SKIP with a mistake that the
 * listing part of run.py must find.
 */
#include <dirent.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static void show(const char *name)
{
	char path[4096], text[128];
	ssize_t n = -1;
	int fd;

	snprintf(path, sizeof(path), ".git/refs/heads/%s", name);
	fd = open(path, O_RDONLY);
	if (fd >= 0) {
		n = read(fd, text, sizeof(text));
		close(fd);
	}
	if (n > 0)
		printf("%.*s %s\n", (int)strcspn(text, "\n"), text, name);
#ifndef SKIP
	else
		fprintf(stderr, "warning: ignoring broken ref refs/heads/%s\n", name);
#endif
}

int main(void)
{
	char names[64][256];
	struct dirent *entry;
	int count = 0;
	DIR *dir = opendir(".git/refs/heads");

	if (!dir)
		return 1;
	while ((entry = readdir(dir))) {
		if (*entry->d_name == '.' || entry->d_type != DT_REG)
			continue;
#ifdef FIRST
		if (count < 64)
			strcpy(names[count++], entry->d_name);
#else
		show(entry->d_name);
#endif
	}
	closedir(dir);
	for (int i = 0; i < count; i++)
		show(names[i]);
	(void)names;
	return 0;
}

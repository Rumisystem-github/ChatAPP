//rumichat-legacy:古い環境向け。GTK2で最小機能、TLSだけ最新
#include <gtk/gtk.h>

int main(int argc, char **argv) {
	gtk_init(&argc, &argv);
	GtkWidget *window = gtk_window_new(GTK_WINDOW_TOPLEVEL);
	gtk_window_set_title(GTK_WINDOW(window), "rumichat-legacy");
	gtk_window_set_default_size(GTK_WINDOW(window), 800, 600);
	GtkWidget *label = gtk_label_new("rumichat-legacy (GTK2)");
	gtk_container_add(GTK_CONTAINER(window), label);
	g_signal_connect(window, "destroy", G_CALLBACK(gtk_main_quit), NULL);
	gtk_widget_show_all(window);
	gtk_main();
	return 0;
}

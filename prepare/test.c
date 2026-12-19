int main() {
    int i = 0;
    int x = 0;
    while (i <= 100) {
        x = x + i;
        i = i + 1;
    }
    putint(x);
    return x;
}
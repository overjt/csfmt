class C
{
    int Bar() { return 0; }
    int Baz() { return 0; }

    int Goo =>
#if true
            Bar();
#else
            return Baz();
#endif

}
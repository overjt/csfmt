class C
{
    int Bar() { return 0; }
    int Baz() { return 0; }

    int Goo =>
#if false
            return Bar();
#else
            Baz();
#endif

}
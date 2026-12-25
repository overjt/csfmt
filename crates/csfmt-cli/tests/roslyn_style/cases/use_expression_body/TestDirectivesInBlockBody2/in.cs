class C
{
    int Bar() { return 0; }
    int Baz() { return 0; }

    int Goo
    {
        get
        {
#if false
            return Bar();
#else
            return Baz();
#endif
        }
    }
}
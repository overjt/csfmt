class C
{
    void Bar() => Bar();

    void Goo()
    {
        // Comment
        Bar();
    }
}
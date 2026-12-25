using System;

class C
{
    Exception Test() { return new Exception(); }

    void Goo()
    {
        void Bar()
        {
            throw Test(); // Comment
        }
    }
}